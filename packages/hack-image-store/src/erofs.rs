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
use std::collections::{BTreeMap, BTreeSet, HashMap};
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

/// Maximum total buffered inline-tail bytes retained in memory during a single
/// [`ErofsStreamWriter`] build before gracefully falling back to `FLAT_PLAIN` blocks.
const MAX_INLINE_TAIL_BUDGET_BYTES: usize = 64 * 1024 * 1024;

/// Reserve room in a metadata block for up to a 64-byte extended inode plus 32 bytes
/// of inline xattrs so any inline tail is guaranteed to fit inside one metadata block.
const INLINE_TAIL_HEADER_RESERVE: usize = 96;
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
        inline_dir: bool,
    },
    RegFile {
        raw_blkaddr: u32,
        size: u64,
        inline_tail: Option<Box<[u8]>>,
    },
    Symlink {
        raw_blkaddr: u32,
        size: u64,
        inline_tail: Option<Box<[u8]>>,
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
                inline_dir: false,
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

    fn inline_payload_len(&self) -> usize {
        match &self.kind {
            NodeKind::RegFile { inline_tail, .. } | NodeKind::Symlink { inline_tail, .. } => {
                inline_tail.as_deref().map_or(0, <[u8]>::len)
            }
            NodeKind::Dir {
                inline_dir: true,
                size,
                ..
            } => *size as usize,
            _ => 0,
        }
    }

    fn is_flat_inline(&self) -> bool {
        match &self.kind {
            NodeKind::RegFile { inline_tail, .. } | NodeKind::Symlink { inline_tail, .. } => {
                inline_tail.is_some()
            }
            NodeKind::Dir { inline_dir, .. } => *inline_dir,
            _ => false,
        }
    }

    fn metadata_slots(&self, nlink: u32) -> u64 {
        let base_bytes = if self.needs_extended_inode(nlink) {
            64usize
        } else {
            32usize
        };
        let xattr_bytes = if self.has_opaque_xattr() {
            OPAQUE_XATTR_BYTES
        } else {
            0usize
        };
        let tail_bytes = self.inline_payload_len();
        (base_bytes + xattr_bytes + tail_bytes).div_ceil(EROFS_ISLOT_SIZE) as u64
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
    compact_on_finish: bool,
    inline_tail_bytes_used: usize,
    inline_tail_budget_bytes: usize,
    dedup_full_blocks: HashMap<(u32, [u8; 32]), u32>,
}

/// Returned by payload writers: `(raw_blkaddr, exact_size, optional_flat_inline_tail)`.
type WrittenPayload = (u32, u64, Option<Box<[u8]>>);

// Parent inode, leaf name and parent edges borrowed from the validated tar path.
type TrackedParent<'a> = (usize, &'a str, Vec<(usize, &'a str)>);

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
            compact_on_finish: false,
            inline_tail_bytes_used: 0,
            inline_tail_budget_bytes: MAX_INLINE_TAIL_BUDGET_BYTES,
            dedup_full_blocks: HashMap::new(),
        })
    }

    /// Stream every entry of a tar archive directly into block-aligned EROFS data blocks.
    ///
    /// Wraps `reader` in a [`BoundedStreamReader`] capped at
    /// [`ErofsBuildLimits::effective_decoded_tar_bytes`] and iterates raw tar headers
    /// so PAX/GNU extensions are validated against [`ErofsBuildLimits::max_extension_bytes`]
    /// before any extension buffer allocation occurs.
    pub fn ingest_tar_archive<R: Read>(&mut self, reader: R) -> Result<(), StoreError> {
        self.ingest_tar_archive_inner(reader, false)
    }

    /// Stream one OCI tar layer in base-to-top order into a squashed single-disk EROFS tree.
    /// The output file must be open for reading and writing so finish can move live blocks.
    ///
    /// Applies exact OCI OverlayFS layer semantics against all previously ingested layers:
    /// - `.wh..wh..opq` removes all prior-layer children of the directory while preserving
    ///   entries introduced by the current layer (regardless of tar entry order).
    /// - `.wh.<name>` removes `<name>` from the parent directory unless replaced by the
    ///   current layer; if `<name>` is replaced with a directory in the current layer,
    ///   prior-layer children under `<name>` are pruned.
    /// - No whiteout char devices or opaque xattrs are emitted into the final flattened image,
    ///   and [`Self::finish`] compacts any shadowed/deleted payload blocks in-place.
    pub fn ingest_oci_layer_squashed<R: Read>(&mut self, reader: R) -> Result<(), StoreError> {
        if self.options.whiteout_mode != WhiteoutMode::OverlayFs {
            return Err(StoreError::invalid_manifest(
                None,
                "squashed EROFS ingestion requires WhiteoutMode::OverlayFs",
            ));
        }
        self.compact_on_finish = true;
        self.ingest_tar_archive_inner(reader, true)
    }

    fn ingest_tar_archive_inner<R: Read>(
        &mut self,
        reader: R,
        squashed_layer: bool,
    ) -> Result<(), StoreError> {
        let layer_start_node_id = self.nodes.len();
        let mut layer_written: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
        let mut layer_whiteouts: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
        let mut layer_opaque_dirs: BTreeSet<usize> = BTreeSet::new();
        let mut explicit_dirs = BTreeSet::new();
        let mut last_entry_seq: BTreeMap<(usize, String), u64> = BTreeMap::new();
        let mut pending_squashed_hardlinks: Vec<(usize, String, String, String, u64)> = Vec::new();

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

            let (parent_id, name, is_root, parent_chain) = {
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
                    (0usize, String::new(), true, Vec::new())
                } else if squashed_layer {
                    let (pid, leaf, chain) = self.ensure_parent_dirs_slices_tracked(&components)?;
                    (pid, leaf.to_owned(), false, chain)
                } else {
                    let (pid, leaf) = self.ensure_parent_dirs_slices(&components)?;
                    (pid, leaf.to_owned(), false, Vec::new())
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
                    if squashed_layer {
                        layer_opaque_dirs.insert(parent_id);
                        self.prune_prior_layer_entries(
                            parent_id,
                            layer_start_node_id,
                            &layer_written,
                            &explicit_dirs,
                            false,
                        );
                    } else if let NodeKind::Dir { opaque, .. } = &mut self.nodes[parent_id].kind {
                        *opaque = true;
                    }
                    continue;
                }
                if let Some(target_name) = name.strip_prefix(".wh.")
                    && !target_name.is_empty()
                    && target_name != "."
                    && target_name != ".."
                {
                    if squashed_layer {
                        layer_whiteouts
                            .entry(parent_id)
                            .or_default()
                            .insert(target_name.to_owned());
                    } else {
                        // Record OCI whiteout markers separately and resolve them against the
                        // complete same-layer tree in `finish()`, so a `.wh.<name>` appearing
                        // after a same-layer replacement never erases the same-layer entry.
                        if let NodeKind::Dir { whiteouts, .. } = &mut self.nodes[parent_id].kind {
                            whiteouts.insert(target_name.to_owned());
                        }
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

            if squashed_layer {
                for (p_dir, seg) in parent_chain {
                    let names = layer_written.entry(p_dir).or_default();
                    if !names.contains(seg) {
                        names.insert(seg.to_owned());
                    }
                }
                layer_written
                    .entry(parent_id)
                    .or_default()
                    .insert(name.clone());
                last_entry_seq.insert((parent_id, name.clone()), raw_headers_seen);
            }

            match entry_type {
                tar::EntryType::Directory => {
                    let existing = self.lookup_child(parent_id, &name);
                    if let Some(existing_id) = existing
                        && self.nodes[existing_id].is_dir()
                    {
                        if squashed_layer && existing_id < layer_start_node_id {
                            explicit_dirs.insert(existing_id);
                        }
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
                    let (raw_blkaddr, actual_size, inline_tail) =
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
                            inline_tail,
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
                    let (raw_blkaddr, size, inline_tail) =
                        self.write_slice_blocks(&target_bytes)?;
                    let node_id = self.push_node(Node {
                        mode: S_IFLNK | 0o777,
                        uid,
                        gid,
                        mtime: 0,
                        kind: NodeKind::Symlink {
                            raw_blkaddr,
                            size,
                            inline_tail,
                        },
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
                    if squashed_layer {
                        // Defer squashed hardlink resolution until after all opaque-dir and
                        // `.wh.<name>` deletions for this layer have been applied so hardlinks
                        // can never resurrect whited-out lower-layer payloads regardless of tar order.
                        pending_squashed_hardlinks.push((
                            parent_id,
                            name,
                            raw_path_owned,
                            link_str,
                            raw_headers_seen,
                        ));
                    } else {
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
        if squashed_layer {
            for dir_id in layer_opaque_dirs {
                self.prune_prior_layer_entries(
                    dir_id,
                    layer_start_node_id,
                    &layer_written,
                    &explicit_dirs,
                    false,
                );
            }
            for (dir_id, targets) in layer_whiteouts {
                for target_name in targets {
                    let replaced_in_layer = layer_written
                        .get(&dir_id)
                        .is_some_and(|written| written.contains(&target_name));
                    if replaced_in_layer {
                        // If a directory from a lower layer was both whited-out and recreated in
                        // this layer, discard all prior-layer descendants while keeping this layer's.
                        if let Some(existing_id) = self.lookup_child(dir_id, &target_name)
                            && existing_id < layer_start_node_id
                            && self.nodes[existing_id].is_dir()
                        {
                            self.prune_prior_layer_entries(
                                existing_id,
                                layer_start_node_id,
                                &layer_written,
                                &explicit_dirs,
                                true,
                            );
                        }
                    } else if let NodeKind::Dir { children, .. } = &mut self.nodes[dir_id].kind {
                        children.remove(&target_name);
                    }
                }
            }
            // Filter to active (non-superseded) squashed hardlinks, unlink any shadowed lower
            // destinations they replace, and resolve chains transitively against the effective
            // post-whiteout namespace (rejecting missing targets, cycles, and directory links).
            let mut unresolved: Vec<(usize, String, String, String)> = pending_squashed_hardlinks
                .into_iter()
                .filter(|(parent_id, name, _, _, link_seq)| {
                    last_entry_seq.get(&(*parent_id, name.clone())) == Some(link_seq)
                })
                .map(|(parent_id, name, raw_path_owned, link_str, _)| {
                    (parent_id, name, raw_path_owned, link_str)
                })
                .collect();
            for (parent_id, name, _, _) in &unresolved {
                if let NodeKind::Dir { children, .. } = &mut self.nodes[*parent_id].kind {
                    children.remove(name);
                }
            }
            while !unresolved.is_empty() {
                let mut next_unresolved = Vec::new();
                let mut progressed = false;
                for (parent_id, name, raw_path_owned, link_str) in unresolved {
                    let target_components =
                        sanitize_tar_path_slices(&link_str, &self.options.limits)?;
                    if let Some(target_id) = self.resolve_path_slices(&target_components) {
                        if self.nodes[target_id].is_dir() {
                            return Err(StoreError::UnsafeTarPath {
                                raw_path: raw_path_owned,
                                reason: "hardlinks to directories are forbidden".to_owned(),
                            });
                        }
                        self.insert_child(parent_id, name, target_id)?;
                        progressed = true;
                    } else {
                        next_unresolved.push((parent_id, name, raw_path_owned, link_str));
                    }
                }
                if !progressed {
                    let (_, _, raw_path_owned, link_str) = next_unresolved.remove(0);
                    return Err(StoreError::UnsafeTarPath {
                        raw_path: raw_path_owned,
                        reason: format!(
                            "hardlink target '{link_str}' does not exist in layer or forms a cycle"
                        ),
                    });
                }
                unresolved = next_unresolved;
            }
        }
        Ok(())
    }

    /// Remove all prior-layer descendants under `dir_id` while preserving entries introduced
    /// or updated in the current layer (`node_id >= layer_start_node_id` or recorded in
    /// `layer_written`).
    fn prune_prior_layer_entries(
        &mut self,
        dir_id: usize,
        layer_start_node_id: usize,
        layer_written: &BTreeMap<usize, BTreeSet<String>>,
        explicit_dirs: &BTreeSet<usize>,
        hide_directory: bool,
    ) {
        // An opaque marker hides descendants, but keeps the containing directory.
        // When an upper entry implicitly recreates a hidden parent, give it the
        // same defaults as a new parent, independent of the marker position.
        if hide_directory && !explicit_dirs.contains(&dir_id) {
            let dir = &mut self.nodes[dir_id];
            dir.mode = S_IFDIR | 0o755;
            dir.uid = 0;
            dir.gid = 0;
        }
        let child_entries: Vec<(String, usize)> = match &self.nodes[dir_id].kind {
            NodeKind::Dir { children, .. } => {
                children.iter().map(|(k, &v)| (k.clone(), v)).collect()
            }
            _ => return,
        };
        let written_here = layer_written.get(&dir_id);
        let mut to_remove = Vec::new();
        let mut dirs_to_prune = Vec::new();
        for (name, child_id) in child_entries {
            if child_id >= layer_start_node_id {
                continue;
            }
            let written_in_layer = written_here.is_some_and(|set| set.contains(&name));
            if self.nodes[child_id].is_dir() {
                if written_in_layer || layer_written.contains_key(&child_id) {
                    dirs_to_prune.push(child_id);
                } else {
                    to_remove.push(name);
                }
            } else if !written_in_layer {
                to_remove.push(name);
            }
        }
        if let NodeKind::Dir { children, .. } = &mut self.nodes[dir_id].kind {
            for name in to_remove {
                children.remove(&name);
            }
        }
        for sub_dir in dirs_to_prune {
            self.prune_prior_layer_entries(
                sub_dir,
                layer_start_node_id,
                layer_written,
                explicit_dirs,
                true,
            );
        }
    }

    /// Compact unreachable/shadowed data blocks in-place so overwritten or whited-out files
    /// from earlier squashed layers occupy zero blocks in the finalized EROFS image.
    ///
    /// Deduplicated block ranges shared by multiple reachable inodes are moved once and
    /// all referencing inodes are updated together to point at the compacted `new_blk`.
    fn compact_dead_payload_blocks(&mut self, order: &[usize]) -> Result<(), StoreError> {
        let block_size = self.options.block_size.bytes();
        let block_size_u64 = self.options.block_size.bytes_u64();

        // Group reachable external data block ranges by unique `raw_blkaddr` so deduplicated
        // files share one compacted copy and inline-only files (`blocks == 0`) take 0 blocks.
        let mut live_by_blk: BTreeMap<u32, (u32, Vec<usize>)> = BTreeMap::new();
        for &node_id in order {
            let (raw_blkaddr, size, has_inline_tail) = match &self.nodes[node_id].kind {
                NodeKind::RegFile {
                    raw_blkaddr,
                    size,
                    inline_tail,
                }
                | NodeKind::Symlink {
                    raw_blkaddr,
                    size,
                    inline_tail,
                } => (*raw_blkaddr, *size, inline_tail.is_some()),
                _ => continue,
            };
            let blocks_u64 = if has_inline_tail {
                size / block_size_u64
            } else {
                size.div_ceil(block_size_u64)
            };
            if blocks_u64 == 0 || raw_blkaddr == 0 {
                continue;
            }
            let blocks = u32::try_from(blocks_u64).map_err(|_| {
                StoreError::invalid_erofs(None, "payload block count overflowed u32")
            })?;
            let entry = live_by_blk
                .entry(raw_blkaddr)
                .or_insert_with(|| (blocks, Vec::new()));
            entry.0 = entry.0.max(blocks);
            entry.1.push(node_id);
        }

        let live_blocks: u64 = live_by_blk
            .values()
            .map(|(blocks, _)| u64::from(*blocks))
            .fold(0u64, u64::saturating_add);
        let current_data_blocks = u64::from(self.next_blk.saturating_sub(1));
        if live_blocks >= current_data_blocks {
            return Ok(());
        }

        self.writer.flush().map_err(|e| {
            StoreError::io("failed to flush EROFS blocks before compaction", None, e)
        })?;

        let file = self.writer.get_mut();
        let mut write_blk: u32 = 1;
        let mut buf = vec![0u8; EROFS_WRITE_BUF_SIZE];
        for (old_blk, (blocks, node_ids)) in live_by_blk {
            let new_blk = write_blk;
            if new_blk != old_blk {
                let mut remaining_bytes = u64::from(blocks) * block_size_u64;
                let mut src_off = u64::from(old_blk) * block_size_u64;
                let mut dst_off = u64::from(new_blk) * block_size_u64;
                while remaining_bytes > 0 {
                    let chunk = (remaining_bytes as usize).min(buf.len());
                    file.seek(SeekFrom::Start(src_off)).map_err(|e| {
                        StoreError::io("failed seeking EROFS source block", None, e)
                    })?;
                    file.read_exact(&mut buf[..chunk]).map_err(|e| {
                        StoreError::io("failed reading EROFS block for compaction", None, e)
                    })?;
                    file.seek(SeekFrom::Start(dst_off))
                        .map_err(|e| StoreError::io("failed seeking EROFS dest block", None, e))?;
                    file.write_all(&buf[..chunk]).map_err(|e| {
                        StoreError::io("failed writing compacted EROFS block", None, e)
                    })?;
                    src_off += chunk as u64;
                    dst_off += chunk as u64;
                    remaining_bytes -= chunk as u64;
                }
                for node_id in node_ids {
                    match &mut self.nodes[node_id].kind {
                        NodeKind::RegFile { raw_blkaddr, .. }
                        | NodeKind::Symlink { raw_blkaddr, .. } => {
                            *raw_blkaddr = new_blk;
                        }
                        _ => {}
                    }
                }
            }
            write_blk = write_blk.saturating_add(blocks);
        }

        let new_end_bytes = u64::from(write_blk) * (block_size as u64);
        file.set_len(new_end_bytes)
            .map_err(|e| StoreError::io("failed truncating compacted EROFS file", None, e))?;
        file.seek(SeekFrom::Start(new_end_bytes))
            .map_err(|e| StoreError::io("failed seeking to compacted EROFS end", None, e))?;
        self.next_blk = write_blk;
        // Preserve `self.unpacked_bytes` as cumulative streamed tar payload bytes (matching
        // `LayerRecord::unpacked_bytes`) regardless of whether dead blocks were compacted.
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

        // Ordinary tar callers can supply a write-only file. Only the squash path
        // requires read access to move live payloads over shadowed blocks.
        if self.compact_on_finish {
            self.compact_dead_payload_blocks(&order)?;
        }

        let block_size = self.options.block_size.bytes();
        let blkszbits = self.options.block_size.blkszbits();
        let max_inline_dir_bytes = self.max_inline_tail_len();

        // 1.5 Mark directories whose entire sorted dirent table fits inside one metadata
        //     block alongside their inode + inline xattr as `EROFS_INODE_FLAT_INLINE`.
        //     Exact serialized byte length depends only on entry names (not final `nid`s).
        for &node_id in &order {
            if let NodeKind::Dir {
                children,
                raw_blkaddr,
                size,
                inline_dir,
                ..
            } = &mut self.nodes[node_id].kind
            {
                let entry_count = children.len().saturating_add(2);
                let name_bytes = children
                    .keys()
                    .map(String::len)
                    .fold(3usize, usize::saturating_add); // "." (1) + ".." (2)
                let dir_bytes = entry_count
                    .saturating_mul(EROFS_DIRENT_SIZE)
                    .saturating_add(name_bytes);
                if dir_bytes > 0 && dir_bytes <= max_inline_dir_bytes {
                    *inline_dir = true;
                    *raw_blkaddr = 0;
                    *size = dir_bytes as u64;
                }
            }
        }

        // 2. Assign deterministic EROFS inode slot numbers (`nid >= 1`, starting at slot 1
        //    so slot 0 is reserved zero padding and no inode ever has `nid == 0`).
        //    Also ensure no inode + inline xattr + inline tail straddles a block boundary.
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

        // 3. Write external directory blocks for large directories (`inline_dir == false`)
        //    starting at `self.next_blk` without cloning child BTreeMaps.
        let mut dir_updates: Vec<(usize, u32, u64)> = Vec::new();
        let mut dir_block_buf = [0u8; EROFS_BLOCK_SIZE_16K];
        let max_output_bytes = self.options.limits.max_output_bytes;
        {
            let nodes = &self.nodes;
            let mut entries: Vec<(&str, u64, u8)> = Vec::new();
            for &node_id in &order {
                let NodeKind::Dir {
                    children,
                    inline_dir,
                    ..
                } = &nodes[node_id].kind
                else {
                    continue;
                };
                if *inline_dir {
                    continue;
                }

                collect_sorted_dir_entries(
                    children,
                    nodes,
                    &nids,
                    nids[node_id],
                    nids[parents[node_id]],
                    &mut entries,
                );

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
        let mut inline_dir_entries: Vec<(&str, u64, u8)> = Vec::new();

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
            let data_offset = encode_inode(
                &self.nodes[node_id],
                nid,
                nlinks[node_id],
                &mut meta_block_buf[off_in_block..block_size],
            )?;
            if let NodeKind::Dir {
                children,
                inline_dir: true,
                size,
                ..
            } = &self.nodes[node_id].kind
            {
                collect_sorted_dir_entries(
                    children,
                    &self.nodes,
                    &nids,
                    nid,
                    nids[parents[node_id]],
                    &mut inline_dir_entries,
                );
                let dir_len = *size as usize;
                let dst = &mut meta_block_buf[off_in_block + data_offset..block_size];
                if dst.len() < dir_len {
                    return Err(StoreError::invalid_erofs(
                        None,
                        "metadata block buffer too small for FLAT_INLINE directory",
                    ));
                }
                let written = encode_dir_block_slice(&inline_dir_entries, dst);
                debug_assert_eq!(written, dir_len);
            }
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
        // Trim any trailing space left behind by content-block deduplication rewinds.
        let exact_image_bytes = u64::from(total_blocks) * (block_size as u64);
        file.set_len(exact_image_bytes)
            .map_err(|e| StoreError::io("failed to set final EROFS image length", None, e))?;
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

    fn ensure_parent_dirs_slices_tracked<'a>(
        &mut self,
        components: &[&'a str],
    ) -> Result<TrackedParent<'a>, StoreError> {
        let mut current = 0usize;
        let (&last, parents) = components
            .split_last()
            .ok_or_else(|| StoreError::invalid_erofs(None, "empty path components"))?;
        let mut chain = Vec::with_capacity(parents.len());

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
            chain.push((current, segment));
            current = next_id;
        }

        Ok((current, last, chain))
    }

    fn resolve_path_slices(&self, components: &[&str]) -> Option<usize> {
        let mut current = 0usize;
        for &segment in components {
            current = self.lookup_child(current, segment)?;
        }
        Some(current)
    }

    fn max_inline_tail_len(&self) -> usize {
        self.options
            .block_size
            .bytes()
            .saturating_sub(INLINE_TAIL_HEADER_RESERVE)
    }

    fn can_inline_tail(&self, tail_len: usize) -> bool {
        tail_len > 0
            && tail_len <= self.max_inline_tail_len()
            && self.inline_tail_bytes_used.saturating_add(tail_len) <= self.inline_tail_budget_bytes
    }

    fn commit_or_dedup_written_blocks(
        &mut self,
        start_blk: u32,
        blocks: u32,
        digest: [u8; 32],
    ) -> Result<u32, StoreError> {
        if blocks == 0 {
            return Ok(0);
        }
        if let Some(&existing_blk) = self.dedup_full_blocks.get(&(blocks, digest)) {
            let rewind_off = u64::from(start_blk) * self.options.block_size.bytes_u64();
            self.writer.seek(SeekFrom::Start(rewind_off)).map_err(|e| {
                StoreError::io("failed rewinding deduplicated EROFS blocks", None, e)
            })?;
            return Ok(existing_blk);
        }
        self.advance_blocks(blocks)?;
        self.dedup_full_blocks.insert((blocks, digest), start_blk);
        Ok(start_blk)
    }

    fn stream_payload_blocks<R: Read>(
        &mut self,
        reader: &mut R,
        declared_size: u64,
    ) -> Result<WrittenPayload, StoreError> {
        if declared_size == 0 {
            return Ok((0, 0, None));
        }

        let block_size = self.options.block_size.bytes();
        let block_size_u64 = self.options.block_size.bytes_u64();
        let declared_full_blocks = u32::try_from(declared_size / block_size_u64)
            .map_err(|_| StoreError::invalid_erofs(None, "file block count overflowed u32"))?;
        self.check_additional_blocks(declared_full_blocks)?;

        let start_blk = self.next_blk;
        let mut written: u64 = 0;
        let mut full_blocks_written: u32 = 0;
        let mut hasher = Sha256::new();
        let mut pending = Vec::with_capacity(block_size);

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

            let mut slice = &self.copy_buf[..n];
            if !pending.is_empty() {
                let need = block_size - pending.len();
                if slice.len() < need {
                    pending.extend_from_slice(slice);
                    continue;
                }
                pending.extend_from_slice(&slice[..need]);
                slice = &slice[need..];
                full_blocks_written = full_blocks_written.checked_add(1).ok_or_else(|| {
                    StoreError::invalid_erofs(None, "file block count overflowed u32")
                })?;
                self.check_additional_blocks(full_blocks_written)?;
                hasher.update(&pending);
                self.writer
                    .write_all(&pending)
                    .map_err(|e| StoreError::io("failed writing EROFS file data block", None, e))?;
                pending.clear();
            }

            let whole_bytes = (slice.len() / block_size) * block_size;
            if whole_bytes > 0 {
                let whole_blocks = u32::try_from(whole_bytes / block_size).map_err(|_| {
                    StoreError::invalid_erofs(None, "file block count overflowed u32")
                })?;
                full_blocks_written =
                    full_blocks_written
                        .checked_add(whole_blocks)
                        .ok_or_else(|| {
                            StoreError::invalid_erofs(None, "file block count overflowed u32")
                        })?;
                self.check_additional_blocks(full_blocks_written)?;
                hasher.update(&slice[..whole_bytes]);
                self.writer
                    .write_all(&slice[..whole_bytes])
                    .map_err(|e| StoreError::io("failed writing EROFS file data block", None, e))?;
            }
            if whole_bytes < slice.len() {
                pending.extend_from_slice(&slice[whole_bytes..]);
            }
        }

        if written == 0 {
            return Ok((0, 0, None));
        }

        if self.can_inline_tail(pending.len()) {
            let tail_len = pending.len();
            self.inline_tail_bytes_used = self.inline_tail_bytes_used.saturating_add(tail_len);
            let raw_blkaddr = if full_blocks_written > 0 {
                let digest: [u8; 32] = hasher.finalize().into();
                self.commit_or_dedup_written_blocks(start_blk, full_blocks_written, digest)?
            } else {
                0
            };
            return Ok((raw_blkaddr, written, Some(pending.into_boxed_slice())));
        }

        if !pending.is_empty() {
            let pad = block_size - pending.len();
            full_blocks_written = full_blocks_written.checked_add(1).ok_or_else(|| {
                StoreError::invalid_erofs(None, "file block count overflowed u32")
            })?;
            self.check_additional_blocks(full_blocks_written)?;
            hasher.update(&pending);
            hasher.update(&ZERO_BLOCK[..pad]);
            self.writer
                .write_all(&pending)
                .map_err(|e| StoreError::io("failed writing EROFS file data block", None, e))?;
            self.writer
                .write_all(&ZERO_BLOCK[..pad])
                .map_err(|e| StoreError::io("failed padding EROFS data block", None, e))?;
        }

        let digest: [u8; 32] = hasher.finalize().into();
        let raw_blkaddr =
            self.commit_or_dedup_written_blocks(start_blk, full_blocks_written, digest)?;
        Ok((raw_blkaddr, written, None))
    }

    fn write_slice_blocks(&mut self, bytes: &[u8]) -> Result<WrittenPayload, StoreError> {
        let len = bytes.len() as u64;
        if len == 0 {
            return Ok((0, 0, None));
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
        let full_blocks = u32::try_from(bytes.len() / block_size)
            .map_err(|_| StoreError::invalid_erofs(None, "payload block count overflowed u32"))?;
        let whole_bytes = (full_blocks as usize) * block_size;
        let tail = &bytes[whole_bytes..];

        if self.can_inline_tail(tail.len()) {
            self.inline_tail_bytes_used = self.inline_tail_bytes_used.saturating_add(tail.len());
            let raw_blkaddr = if full_blocks > 0 {
                let digest: [u8; 32] = Sha256::digest(&bytes[..whole_bytes]).into();
                if let Some(&existing_blk) = self.dedup_full_blocks.get(&(full_blocks, digest)) {
                    existing_blk
                } else {
                    self.check_additional_blocks(full_blocks)?;
                    let start_blk = self.next_blk;
                    self.writer.write_all(&bytes[..whole_bytes]).map_err(|e| {
                        StoreError::io("failed writing EROFS payload block", None, e)
                    })?;
                    self.advance_blocks(full_blocks)?;
                    self.dedup_full_blocks
                        .insert((full_blocks, digest), start_blk);
                    start_blk
                }
            } else {
                0
            };
            return Ok((raw_blkaddr, len, Some(tail.to_vec().into_boxed_slice())));
        }

        let blocks = u32::try_from(bytes.len().div_ceil(block_size))
            .map_err(|_| StoreError::invalid_erofs(None, "payload block count overflowed u32"))?;
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let rem = bytes.len() % block_size;
        if rem != 0 {
            hasher.update(&ZERO_BLOCK[..block_size - rem]);
        }
        let digest: [u8; 32] = hasher.finalize().into();
        if let Some(&existing_blk) = self.dedup_full_blocks.get(&(blocks, digest)) {
            return Ok((existing_blk, len, None));
        }

        self.check_additional_blocks(blocks)?;
        let start_blk = self.next_blk;
        self.writer
            .write_all(bytes)
            .map_err(|e| StoreError::io("failed writing EROFS payload block", None, e))?;
        if rem != 0 {
            self.writer
                .write_all(&ZERO_BLOCK[..block_size - rem])
                .map_err(|e| StoreError::io("failed padding EROFS payload block", None, e))?;
        }
        self.advance_blocks(blocks)?;
        self.dedup_full_blocks.insert((blocks, digest), start_blk);
        Ok((start_blk, len, None))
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

fn collect_sorted_dir_entries<'a>(
    children: &'a BTreeMap<String, usize>,
    nodes: &[Node],
    nids: &[u64],
    self_nid: u64,
    parent_nid: u64,
    entries: &mut Vec<(&'a str, u64, u8)>,
) {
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
}

fn encode_dir_block_slice(chunk: &[(&str, u64, u8)], out: &mut [u8]) -> usize {
    let mut nameoff = chunk.len() * EROFS_DIRENT_SIZE;
    for (idx, (name, nid, file_type)) in chunk.iter().enumerate() {
        let off = idx * EROFS_DIRENT_SIZE;
        out[off..off + 8].copy_from_slice(&nid.to_le_bytes());
        out[off + 8..off + 10].copy_from_slice(&(nameoff as u16).to_le_bytes());
        out[off + 10] = *file_type;
        out[off + 11] = 0;

        let name_bytes = name.as_bytes();
        out[nameoff..nameoff + name_bytes.len()].copy_from_slice(name_bytes);
        nameoff += name_bytes.len();
    }
    nameoff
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
        let nameoff = encode_dir_block_slice(chunk, block);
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
                    let (raw_blkaddr, size, inline_tail) = writer.write_slice_blocks(data)?;
                    let id = writer.push_node(Node {
                        mode: S_IFREG | (*mode & 0o7777),
                        uid: *uid,
                        gid: *gid,
                        mtime: 0,
                        kind: NodeKind::RegFile {
                            raw_blkaddr,
                            size,
                            inline_tail,
                        },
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
                    let (raw_blkaddr, size, inline_tail) =
                        writer.write_slice_blocks(target.as_bytes())?;
                    let id = writer.push_node(Node {
                        mode: S_IFLNK | 0o777,
                        uid: *uid,
                        gid: *gid,
                        mtime: 0,
                        kind: NodeKind::Symlink {
                            raw_blkaddr,
                            size,
                            inline_tail,
                        },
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
    datalayout: u16,
    size: u64,
    raw_blkaddr_or_rdev: u32,
    inline_offset: u64,
    inline_len: usize,
    is_opaque: bool,
}

fn encode_inode(node: &Node, nid: u64, nlink: u32, out: &mut [u8]) -> Result<usize, StoreError> {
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
    let datalayout = if node.is_flat_inline() {
        EROFS_INODE_FLAT_INLINE
    } else {
        EROFS_INODE_FLAT_PLAIN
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
        let i_format = EROFS_INODE_LAYOUT_EXTENDED | (datalayout << 1);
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
        let i_format = EROFS_INODE_LAYOUT_COMPACT | (datalayout << 1);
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

    let data_offset = if node.has_opaque_xattr() {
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
        xattr_offset + OPAQUE_XATTR_BYTES
    } else {
        xattr_offset
    };

    if let NodeKind::RegFile {
        inline_tail: Some(tail),
        ..
    }
    | NodeKind::Symlink {
        inline_tail: Some(tail),
        ..
    } = &node.kind
    {
        if out.len() < data_offset + tail.len() {
            return Err(StoreError::invalid_erofs(
                None,
                "metadata block buffer too small for FLAT_INLINE tail",
            ));
        }
        out[data_offset..data_offset + tail.len()].copy_from_slice(tail);
    }

    Ok(data_offset)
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

    let mut is_opaque = false;
    let xattr_bytes = if xattr_icount > 0 {
        let bytes = EROFS_XATTR_IBODY_HDR_SIZE + usize::from(xattr_icount - 1) * 4;
        if bytes > limits.max_inline_xattr_bytes {
            return Err(StoreError::LimitExceeded {
                limit: "max_inline_xattr_bytes",
                max: limits.max_inline_xattr_bytes as u64,
                actual: bytes as u64,
            });
        }
        let xattr_off = offset + inode_size;
        if xattr_off + (bytes as u64) > header.image_bytes {
            return Err(StoreError::invalid_erofs(
                path_buf,
                format!("inode nid={nid} inline xattrs exceed image bounds"),
            ));
        }
        file.seek(SeekFrom::Start(xattr_off)).map_err(|e| {
            StoreError::io("failed to seek EROFS inline xattrs", path_buf.clone(), e)
        })?;
        let mut xbuf = vec![0u8; bytes];
        file.read_exact(&mut xbuf).map_err(|e| {
            StoreError::io("failed to read EROFS inline xattrs", path_buf.clone(), e)
        })?;
        is_opaque = parse_has_opaque_xattr(&xbuf, path_buf.as_deref())?;
        bytes as u64
    } else {
        0u64
    };

    // Validate data block range (and inline tail bounds for FLAT_INLINE) for payload-bearing inodes.
    let mut inline_offset = 0u64;
    let mut inline_len = 0usize;
    if matches!(mode & S_IFMT, S_IFREG | S_IFDIR | S_IFLNK) && size > 0 {
        if datalayout == EROFS_INODE_FLAT_INLINE {
            let tail_len = size % block_size;
            if tail_len == 0 {
                return Err(StoreError::invalid_erofs(
                    path_buf,
                    format!("FLAT_INLINE inode nid={nid} has zero tail length (size={size})"),
                ));
            }
            let full_blocks = size / block_size;
            if full_blocks > 0 {
                let end_blk = u64::from(raw_blkaddr_or_rdev).checked_add(full_blocks);
                if raw_blkaddr_or_rdev == 0
                    || end_blk.is_none_or(|end| end > u64::from(header.blocks))
                {
                    return Err(StoreError::invalid_erofs(
                        path_buf,
                        format!(
                            "FLAT_INLINE inode nid={nid} data blocks ({raw_blkaddr_or_rdev} + {full_blocks}) exceed image blocks ({})",
                            header.blocks
                        ),
                    ));
                }
            }
            let tail_off = offset + inode_size + xattr_bytes;
            let tail_off_in_block = tail_off % block_size;
            if tail_off / block_size != offset / block_size
                || tail_off_in_block + tail_len > block_size
                || tail_off.saturating_add(tail_len) > header.image_bytes
            {
                return Err(StoreError::invalid_erofs(
                    path_buf,
                    format!(
                        "FLAT_INLINE inode nid={nid} tail (off={tail_off}, len={tail_len}) crosses block or image bounds"
                    ),
                ));
            }
            inline_offset = tail_off;
            inline_len = tail_len as usize;
        } else {
            let nblocks = size.div_ceil(block_size);
            let end_blk = u64::from(raw_blkaddr_or_rdev).checked_add(nblocks);
            if raw_blkaddr_or_rdev == 0 || end_blk.is_none_or(|end| end > u64::from(header.blocks))
            {
                return Err(StoreError::invalid_erofs(
                    path_buf,
                    format!(
                        "inode nid={nid} data blocks ({raw_blkaddr_or_rdev} + {nblocks}) exceed image blocks ({})",
                        header.blocks
                    ),
                ));
            }
        }
    }

    Ok(DecodedInode {
        mode,
        datalayout,
        size,
        raw_blkaddr_or_rdev,
        inline_offset,
        inline_len,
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
        let remaining = dir_inode.size - blk_idx * block_size_u64;
        let maxsize = usize::try_from(remaining.min(block_size_u64)).unwrap_or(block_size);
        if maxsize < EROFS_DIRENT_SIZE {
            return Err(StoreError::invalid_erofs(
                path_buf,
                "directory block smaller than one dirent",
            ));
        }

        if dir_inode.datalayout == EROFS_INODE_FLAT_INLINE && blk_idx + 1 == nblocks {
            if dir_inode.inline_len != maxsize
                || dir_inode.inline_offset.saturating_add(maxsize as u64) > header.image_bytes
            {
                return Err(StoreError::invalid_erofs(
                    path_buf,
                    "FLAT_INLINE directory tail out of bounds",
                ));
            }
            file.seek(SeekFrom::Start(dir_inode.inline_offset))
                .map_err(|e| {
                    StoreError::io("failed to seek EROFS inline dir block", path_buf.clone(), e)
                })?;
            file.read_exact(&mut block[..maxsize]).map_err(|e| {
                StoreError::io("failed to read EROFS inline dir block", path_buf.clone(), e)
            })?;
        } else {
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
            file.seek(SeekFrom::Start(offset)).map_err(|e| {
                StoreError::io("failed to seek EROFS dir block", path_buf.clone(), e)
            })?;
            file.read_exact(&mut block).map_err(|e| {
                StoreError::io("failed to read EROFS dir block", path_buf.clone(), e)
            })?;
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
    let mut buf = Vec::with_capacity(size.min(64 * 1024));
    if inode.datalayout == EROFS_INODE_FLAT_INLINE {
        let full_bytes = inode.size.saturating_sub(inode.inline_len as u64);
        if full_bytes > 0 {
            let start = u64::from(inode.raw_blkaddr_or_rdev) * u64::from(header.block_size);
            if start.saturating_add(full_bytes) > header.image_bytes {
                return Err(StoreError::invalid_erofs(
                    path_buf,
                    "FLAT_INLINE file full-block prefix extends beyond image bounds",
                ));
            }
            file.seek(SeekFrom::Start(start))
                .map_err(|e| StoreError::io("failed to seek EROFS payload", path_buf.clone(), e))?;
            file.take(full_bytes)
                .read_to_end(&mut buf)
                .map_err(|e| StoreError::io("failed to read EROFS payload", path_buf.clone(), e))?;
        }
        if inode.inline_len > 0 {
            if inode.inline_offset.saturating_add(inode.inline_len as u64) > header.image_bytes {
                return Err(StoreError::invalid_erofs(
                    path_buf,
                    "FLAT_INLINE tail extends beyond image bounds",
                ));
            }
            file.seek(SeekFrom::Start(inode.inline_offset))
                .map_err(|e| {
                    StoreError::io("failed to seek EROFS inline tail", path_buf.clone(), e)
                })?;
            let tail_start = buf.len();
            buf.resize(tail_start + inode.inline_len, 0);
            file.read_exact(&mut buf[tail_start..]).map_err(|e| {
                StoreError::io("failed to read EROFS inline tail", path_buf.clone(), e)
            })?;
        }
    } else {
        let start = u64::from(inode.raw_blkaddr_or_rdev) * u64::from(header.block_size);
        if start.saturating_add(inode.size) > header.image_bytes {
            return Err(StoreError::invalid_erofs(
                path_buf,
                "file payload extends beyond image bounds",
            ));
        }
        file.seek(SeekFrom::Start(start))
            .map_err(|e| StoreError::io("failed to seek EROFS payload", path_buf.clone(), e))?;
        file.take(inode.size)
            .read_to_end(&mut buf)
            .map_err(|e| StoreError::io("failed to read EROFS payload", path_buf.clone(), e))?;
    }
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

#[cfg(test)]
mod flat_inline_and_dedup_tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::Cursor;

    fn make_tar(entries: &[(&str, tar::EntryType, &[u8], Option<&str>)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for &(path, kind, body, link) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(kind);
            header.set_mode(if kind == tar::EntryType::Symlink {
                0o777
            } else {
                0o644
            });
            header.set_size(if kind == tar::EntryType::Regular {
                body.len() as u64
            } else {
                0
            });
            header.set_cksum();
            if let Some(target) = link {
                builder.append_link(&mut header, path, target).unwrap();
            } else {
                builder.append_data(&mut header, path, body).unwrap();
            }
        }
        builder.into_inner().unwrap()
    }

    fn temp_erofs_path(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hack-erofs-inline-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("out.erofs")
    }

    #[test]
    fn flat_inline_packs_small_files_symlinks_and_tails_across_4k_and_16k() {
        for block_size in [ErofsBlockSize::Kib4, ErofsBlockSize::Kib16] {
            let out_path = temp_erofs_path(match block_size {
                ErofsBlockSize::Kib4 => "4k",
                ErofsBlockSize::Kib16 => "16k",
            });
            let bs = block_size.bytes();
            let boundary_fit = bs - INLINE_TAIL_HEADER_RESERVE;
            let boundary_spill = boundary_fit + 1;

            let small_files: Vec<(String, Vec<u8>)> = (0..250)
                .map(|i| (format!("etc/f{i:03}.conf"), format!("k={i}\n").into_bytes()))
                .collect();
            let symlinks: Vec<(String, String)> = (0..250)
                .map(|i| (format!("bin/cmd{i:03}"), "/bin/busybox".to_owned()))
                .collect();
            let exact_block: Vec<u8> = (0..bs).map(|i| (i % 251) as u8).collect();
            let fit_tail: Vec<u8> = (0..boundary_fit).map(|i| ((i * 7) % 251) as u8).collect();
            let spill_tail: Vec<u8> = (0..boundary_spill)
                .map(|i| ((i * 11) % 251) as u8)
                .collect();
            let multi_with_tail: Vec<u8> = (0..(bs * 2 + 333))
                .map(|i| ((i * 13) % 251) as u8)
                .collect();

            let mut tar_entries: Vec<(&str, tar::EntryType, &[u8], Option<&str>)> = Vec::new();
            for (p, b) in &small_files {
                tar_entries.push((p.as_str(), tar::EntryType::Regular, b.as_slice(), None));
            }
            for (p, t) in &symlinks {
                tar_entries.push((p.as_str(), tar::EntryType::Symlink, &[], Some(t.as_str())));
            }
            tar_entries.push((
                "data/exact.bin",
                tar::EntryType::Regular,
                &exact_block,
                None,
            ));
            tar_entries.push(("data/fit.bin", tar::EntryType::Regular, &fit_tail, None));
            tar_entries.push(("data/spill.bin", tar::EntryType::Regular, &spill_tail, None));
            tar_entries.push((
                "data/multi.bin",
                tar::EntryType::Regular,
                &multi_with_tail,
                None,
            ));

            let tar_bytes = make_tar(&tar_entries);
            // Verify write-only File compatibility (no read permission required).
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&out_path)
                .unwrap();
            let mut writer = ErofsStreamWriter::new(
                file,
                ErofsBuildOptions {
                    block_size,
                    ..ErofsBuildOptions::default()
                },
            )
            .unwrap();
            writer.ingest_tar_archive(Cursor::new(tar_bytes)).unwrap();
            let (_f, report) = writer.finish(b"inline-pack-test").unwrap();

            // Previously 500 small files + symlinks alone required 500+ data blocks!
            // With FLAT_INLINE, the entire 504-entry image fits in < 40 blocks.
            assert!(
                report.blocks < 40,
                "expected FLAT_INLINE to pack 500 small files/symlinks tightly (got {} blocks for {:?})",
                report.blocks,
                block_size
            );

            let verified = verify_erofs_image(&out_path).unwrap();
            assert_eq!(verified.regular_files, 254);
            assert_eq!(verified.symlinks, 250);

            assert_eq!(
                read_erofs_file(&out_path, "etc/f042.conf").unwrap(),
                b"k=42\n"
            );
            assert_eq!(
                read_erofs_file(&out_path, "bin/cmd199").unwrap(),
                b"/bin/busybox"
            );
            assert_eq!(
                read_erofs_file(&out_path, "data/exact.bin").unwrap(),
                exact_block
            );
            assert_eq!(
                read_erofs_file(&out_path, "data/fit.bin").unwrap(),
                fit_tail
            );
            assert_eq!(
                read_erofs_file(&out_path, "data/spill.bin").unwrap(),
                spill_tail
            );
            assert_eq!(
                read_erofs_file(&out_path, "data/multi.bin").unwrap(),
                multi_with_tail
            );

            let _ = std::fs::remove_dir_all(out_path.parent().unwrap());
        }
    }

    #[test]
    fn full_block_dedup_and_squashed_compaction_preserve_shared_blocks() {
        let out_path = temp_erofs_path("dedup-squash");
        let payload_a: Vec<u8> = (0..(4096 * 8 + 123))
            .map(|i| ((i * 17) % 251) as u8)
            .collect();
        let payload_dead: Vec<u8> = (0..(4096 * 12)).map(|i| ((i * 29) % 251) as u8).collect();
        let payload_new: Vec<u8> = (0..(4096 * 2 + 55))
            .map(|i| ((i * 31) % 251) as u8)
            .collect();

        // Layer 1: dead file (12 blocks) + two identical copies of payload_a (8 full blocks + 123B inline tail)
        // + third copy sharing the same 8 full blocks with a different inline tail.
        let mut payload_a_diff_tail = payload_a[..(4096 * 8)].to_vec();
        payload_a_diff_tail.extend_from_slice(b"different-tail-bytes");

        let layer1 = make_tar(&[
            ("tmp/dead.bin", tar::EntryType::Regular, &payload_dead, None),
            ("usr/lib/a1.so", tar::EntryType::Regular, &payload_a, None),
            ("usr/lib/a2.so", tar::EntryType::Regular, &payload_a, None),
            (
                "usr/lib/a3.so",
                tar::EntryType::Regular,
                &payload_a_diff_tail,
                None,
            ),
        ]);
        // Layer 2: whiteout dead.bin AND overwrite a1.so while a2.so and a3.so still reference the deduplicated blocks!
        let layer2 = make_tar(&[
            ("tmp/.wh.dead.bin", tar::EntryType::Regular, &[], None),
            ("usr/lib/a1.so", tar::EntryType::Regular, &payload_new, None),
        ]);

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&out_path)
            .unwrap();
        let mut writer = ErofsStreamWriter::new(
            file,
            ErofsBuildOptions {
                block_size: ErofsBlockSize::Kib4,
                ..ErofsBuildOptions::default()
            },
        )
        .unwrap();
        writer
            .ingest_oci_layer_squashed(Cursor::new(layer1))
            .unwrap();
        writer
            .ingest_oci_layer_squashed(Cursor::new(layer2))
            .unwrap();
        let (_f, report) = writer.finish(b"dedup-squash-test").unwrap();

        // Live external data blocks: 8 (shared by a2 & a3) + 2 (a1) = 10 data blocks (+ sb + dirs + meta < 20).
        // Without dedup + compaction this would be 12 + 27 + 3 = 42+ blocks!
        assert!(
            report.blocks < 22,
            "expected dedup + compaction to shrink to <22 blocks (got {})",
            report.blocks
        );

        verify_erofs_image(&out_path).unwrap();
        assert_eq!(
            read_erofs_file(&out_path, "usr/lib/a1.so").unwrap(),
            payload_new
        );
        assert_eq!(
            read_erofs_file(&out_path, "usr/lib/a2.so").unwrap(),
            payload_a
        );
        assert_eq!(
            read_erofs_file(&out_path, "usr/lib/a3.so").unwrap(),
            payload_a_diff_tail
        );
        assert!(
            read_erofs_file(&out_path, "tmp/dead.bin").is_err(),
            "whited-out dead file must not be readable"
        );

        let _ = std::fs::remove_dir_all(out_path.parent().unwrap());
    }

    #[test]
    fn inline_tail_budget_cap_gracefully_falls_back_to_flat_plain() {
        let out_path = temp_erofs_path("budget-cap");
        let files: Vec<(String, Vec<u8>)> = (0..10)
            .map(|i| (format!("f{i}.bin"), vec![(i as u8) + 1; 500]))
            .collect();
        let tar_entries: Vec<(&str, tar::EntryType, &[u8], Option<&str>)> = files
            .iter()
            .map(|(p, b)| (p.as_str(), tar::EntryType::Regular, b.as_slice(), None))
            .collect();
        let tar_bytes = make_tar(&tar_entries);

        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&out_path)
            .unwrap();
        let mut writer = ErofsStreamWriter::new(
            file,
            ErofsBuildOptions {
                block_size: ErofsBlockSize::Kib4,
                ..ErofsBuildOptions::default()
            },
        )
        .unwrap();
        writer.inline_tail_budget_bytes = 1200; // fits first 2 files (1000B), remaining 8 fall back to FLAT_PLAIN
        writer.ingest_tar_archive(Cursor::new(tar_bytes)).unwrap();
        let (_f, _report) = writer.finish(b"budget-cap-test").unwrap();

        verify_erofs_image(&out_path).unwrap();
        for (p, b) in &files {
            assert_eq!(read_erofs_file(&out_path, p).unwrap(), *b);
        }
        let _ = std::fs::remove_dir_all(out_path.parent().unwrap());
    }

    #[test]
    fn flat_inline_directories_pack_small_and_opaque_dirs_while_large_dirs_stay_plain() {
        for block_size in [ErofsBlockSize::Kib4, ErofsBlockSize::Kib16] {
            let out_path = temp_erofs_path(match block_size {
                ErofsBlockSize::Kib4 => "dir-4k",
                ErofsBlockSize::Kib16 => "dir-16k",
            });
            let mut tar_entries: Vec<(String, tar::EntryType, Vec<u8>)> = Vec::new();
            // 200 small directories + 200 empty subdirs + 200 small files (600+ inodes).
            for i in 0..200 {
                tar_entries.push((
                    format!("pkg/d{i:03}/leaf.txt"),
                    tar::EntryType::Regular,
                    format!("leaf-{i}\n").into_bytes(),
                ));
                tar_entries.push((
                    format!("pkg/d{i:03}/empty"),
                    tar::EntryType::Directory,
                    Vec::new(),
                ));
            }
            // Opaque directory (inline xattr + inline dirents together in one metadata block).
            tar_entries.push((
                "opaque/.wh..wh..opq".to_owned(),
                tar::EntryType::Regular,
                Vec::new(),
            ));
            tar_entries.push((
                "opaque/fresh.txt".to_owned(),
                tar::EntryType::Regular,
                b"opaque-ok".to_vec(),
            ));
            // Large multi-block directory (> 400 entries, guaranteed to exceed 4 KiB and 16 KiB inline cap).
            for i in 0..700 {
                tar_entries.push((
                    format!("huge/entry-long-name-padding-{i:04}.txt"),
                    tar::EntryType::Regular,
                    b"x".to_vec(),
                ));
            }

            let mut builder = tar::Builder::new(Vec::new());
            for (path, kind, body) in &tar_entries {
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(*kind);
                header.set_mode(if *kind == tar::EntryType::Directory {
                    0o755
                } else {
                    0o644
                });
                header.set_size(if *kind == tar::EntryType::Regular {
                    body.len() as u64
                } else {
                    0
                });
                header.set_cksum();
                builder
                    .append_data(&mut header, path, body.as_slice())
                    .unwrap();
            }
            let tar_bytes = builder.into_inner().unwrap();

            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&out_path)
                .unwrap();
            let mut writer = ErofsStreamWriter::new(
                file,
                ErofsBuildOptions {
                    block_size,
                    ..ErofsBuildOptions::default()
                },
            )
            .unwrap();
            writer.ingest_tar_archive(Cursor::new(tar_bytes)).unwrap();
            let (_f, report) = writer.finish(b"inline-dir-test").unwrap();

            // Previously 404 dirs + 901 files required > 1,300 blocks; with FLAT_INLINE dirs + files,
            // even on 4 KiB blocks the entire 1,305-inode tree fits in < 70 blocks!
            assert!(
                report.blocks < 75,
                "expected FLAT_INLINE dirs + files to pack tightly (got {} blocks for {:?})",
                report.blocks,
                block_size
            );

            let verified = verify_erofs_image(&out_path).unwrap();
            assert_eq!(verified.opaque_dirs, 1);
            assert_eq!(
                read_erofs_file(&out_path, "pkg/d123/leaf.txt").unwrap(),
                b"leaf-123\n"
            );
            assert_eq!(
                read_erofs_file(&out_path, "opaque/fresh.txt").unwrap(),
                b"opaque-ok"
            );
            assert_eq!(
                read_erofs_file(&out_path, "huge/entry-long-name-padding-0699.txt").unwrap(),
                b"x"
            );
            let opq_entries = list_erofs_dir(&out_path, "opaque").unwrap();
            assert!(opq_entries.iter().any(|e| e.name == "fresh.txt"));

            let _ = std::fs::remove_dir_all(out_path.parent().unwrap());
        }
    }

    #[test]
    fn squashed_hardlinks_respect_whiteouts_opaque_dirs_and_replacements_in_either_order() {
        let make_tar = |entries: &[(&str, tar::EntryType, &[u8], Option<&str>)]| -> Vec<u8> {
            let mut builder = tar::Builder::new(Vec::new());
            for (path, kind, body, link) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(*kind);
                header.set_mode(if *kind == tar::EntryType::Directory {
                    0o755
                } else {
                    0o644
                });
                header.set_size(if *kind == tar::EntryType::Regular {
                    body.len() as u64
                } else {
                    0
                });
                if let Some(target) = link {
                    header.set_link_name(target).unwrap();
                }
                header.set_cksum();
                let payload: &[u8] = if *kind == tar::EntryType::Regular {
                    body
                } else {
                    &[]
                };
                builder.append_data(&mut header, path, payload).unwrap();
            }
            builder.into_inner().unwrap()
        };

        let lower = make_tar(&[
            ("secret", tar::EntryType::Regular, b"classified", None),
            ("dir", tar::EntryType::Directory, b"", None),
            ("dir/hidden", tar::EntryType::Regular, b"old-hidden", None),
            ("keep", tar::EntryType::Regular, b"kept-lower", None),
        ]);

        let run_squash = |tag: &str,
                          upper: &[u8]|
         -> Result<(std::path::PathBuf, ErofsBuildReport), StoreError> {
            let out_path = temp_erofs_path(tag);
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&out_path)
                .unwrap();
            let mut writer = ErofsStreamWriter::new(
                file,
                ErofsBuildOptions {
                    block_size: ErofsBlockSize::Kib4,
                    ..ErofsBuildOptions::default()
                },
            )?;
            writer.ingest_oci_layer_squashed(Cursor::new(lower.as_slice()))?;
            writer.ingest_oci_layer_squashed(Cursor::new(upper))?;
            let (_f, report) = writer.finish(tag.as_bytes())?;
            Ok((out_path, report))
        };

        // 1. `.wh.secret` before hardlink `alias -> secret` must fail closed.
        let wh_then_link = make_tar(&[
            (".wh.secret", tar::EntryType::Regular, b"", None),
            ("alias", tar::EntryType::Link, b"", Some("secret")),
        ]);
        assert!(
            matches!(
                run_squash("hl-wh-first", &wh_then_link),
                Err(StoreError::UnsafeTarPath { .. })
            ),
            "hardlink after whiteout must not resurrect whited-out file"
        );

        // 2. Hardlink `alias -> secret` before `.wh.secret` must also fail closed.
        let link_then_wh = make_tar(&[
            ("alias", tar::EntryType::Link, b"", Some("secret")),
            (".wh.secret", tar::EntryType::Regular, b"", None),
        ]);
        assert!(
            matches!(
                run_squash("hl-link-first", &link_then_wh),
                Err(StoreError::UnsafeTarPath { .. })
            ),
            "hardlink before whiteout must not resurrect whited-out file"
        );

        // 3. Opaque dir before hardlink to lower child must fail closed.
        let opq_then_link = make_tar(&[
            ("dir/.wh..wh..opq", tar::EntryType::Regular, b"", None),
            ("alias", tar::EntryType::Link, b"", Some("dir/hidden")),
        ]);
        assert!(
            matches!(
                run_squash("hl-opq-first", &opq_then_link),
                Err(StoreError::UnsafeTarPath { .. })
            ),
            "hardlink after opaque marker must not resurrect pruned lower child"
        );

        // 4. Hardlink to lower child before opaque dir marker must also fail closed.
        let link_then_opq = make_tar(&[
            ("alias", tar::EntryType::Link, b"", Some("dir/hidden")),
            ("dir/.wh..wh..opq", tar::EntryType::Regular, b"", None),
        ]);
        assert!(
            matches!(
                run_squash("hl-link-opq", &link_then_opq),
                Err(StoreError::UnsafeTarPath { .. })
            ),
            "hardlink before opaque marker must not resurrect pruned lower child"
        );

        // 5. Same-layer replacements (whiteout + new file, opaque dir + new file) plus live lower
        //    hardlink resolve to the effective post-whiteout targets in either marker order.
        let replace_cases = [
            (
                "hl-replace-wh-first",
                make_tar(&[
                    (".wh.secret", tar::EntryType::Regular, b"", None),
                    ("secret", tar::EntryType::Regular, b"public-v2", None),
                    ("alias_secret", tar::EntryType::Link, b"", Some("secret")),
                    ("dir/.wh..wh..opq", tar::EntryType::Regular, b"", None),
                    ("dir/hidden", tar::EntryType::Regular, b"fresh-v2", None),
                    (
                        "alias_hidden",
                        tar::EntryType::Link,
                        b"",
                        Some("dir/hidden"),
                    ),
                    ("alias_keep", tar::EntryType::Link, b"", Some("keep")),
                ]),
            ),
            (
                "hl-replace-markers-last",
                make_tar(&[
                    ("alias_secret", tar::EntryType::Link, b"", Some("secret")),
                    ("secret", tar::EntryType::Regular, b"public-v2", None),
                    (".wh.secret", tar::EntryType::Regular, b"", None),
                    (
                        "alias_hidden",
                        tar::EntryType::Link,
                        b"",
                        Some("dir/hidden"),
                    ),
                    ("dir/hidden", tar::EntryType::Regular, b"fresh-v2", None),
                    ("dir/.wh..wh..opq", tar::EntryType::Regular, b"", None),
                    ("alias_keep", tar::EntryType::Link, b"", Some("keep")),
                ]),
            ),
        ];

        for (tag, upper) in replace_cases {
            let (out_path, _) = run_squash(tag, &upper).expect("replacement hardlinks succeed");
            verify_erofs_image(&out_path).unwrap();
            assert_eq!(read_erofs_file(&out_path, "secret").unwrap(), b"public-v2");
            assert_eq!(
                read_erofs_file(&out_path, "alias_secret").unwrap(),
                b"public-v2"
            );
            assert_eq!(
                read_erofs_file(&out_path, "dir/hidden").unwrap(),
                b"fresh-v2"
            );
            assert_eq!(
                read_erofs_file(&out_path, "alias_hidden").unwrap(),
                b"fresh-v2"
            );
            assert_eq!(
                read_erofs_file(&out_path, "alias_keep").unwrap(),
                b"kept-lower"
            );
            let _ = std::fs::remove_dir_all(out_path.parent().unwrap());
        }

        // 6. Reversed hardlink replacement chain (`.wh.secret`, `alias -> secret`, `secret -> keep`)
        //    must shadow lower `secret` before resolution so `alias` resolves to `keep`, never lower `secret`.
        let reversed_chain = make_tar(&[
            (".wh.secret", tar::EntryType::Regular, b"", None),
            ("alias", tar::EntryType::Link, b"", Some("secret")),
            ("secret", tar::EntryType::Link, b"", Some("keep")),
        ]);
        let (chain_path, _) =
            run_squash("hl-rev-chain", &reversed_chain).expect("reversed chain resolves to keep");
        verify_erofs_image(&chain_path).unwrap();
        assert_eq!(
            read_erofs_file(&chain_path, "secret").unwrap(),
            b"kept-lower"
        );
        assert_eq!(
            read_erofs_file(&chain_path, "alias").unwrap(),
            b"kept-lower"
        );
        let _ = std::fs::remove_dir_all(chain_path.parent().unwrap());

        // 7. Cyclic hardlinks (both 2-cycle and self-cycle, even over existing lower files) fail closed.
        let cycle_two = make_tar(&[
            ("secret", tar::EntryType::Link, b"", Some("keep")),
            ("keep", tar::EntryType::Link, b"", Some("secret")),
        ]);
        assert!(
            matches!(
                run_squash("hl-cycle-2", &cycle_two),
                Err(StoreError::UnsafeTarPath { .. })
            ),
            "cyclic hardlinks must fail closed"
        );
        let cycle_self = make_tar(&[("secret", tar::EntryType::Link, b"", Some("secret"))]);
        assert!(
            matches!(
                run_squash("hl-cycle-self", &cycle_self),
                Err(StoreError::UnsafeTarPath { .. })
            ),
            "self-referencing hardlink must fail closed"
        );

        // 8. Superseded hardlink (earlier link to missing target later replaced by regular file) succeeds.
        let superseded = make_tar(&[
            ("alias", tar::EntryType::Link, b"", Some("nonexistent")),
            ("alias", tar::EntryType::Regular, b"overwritten-file", None),
        ]);
        let (sup_path, _) =
            run_squash("hl-superseded", &superseded).expect("superseded link is skipped");
        verify_erofs_image(&sup_path).unwrap();
        assert_eq!(
            read_erofs_file(&sup_path, "alias").unwrap(),
            b"overwritten-file"
        );
        let _ = std::fs::remove_dir_all(sup_path.parent().unwrap());
    }

    #[test]
    fn squashed_unpacked_bytes_stays_consistent_across_inline_shared_and_external_deletions() {
        let make_tar = |entries: &[(&str, &[u8])]| -> Vec<u8> {
            let mut builder = tar::Builder::new(Vec::new());
            for (path, body) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(tar::EntryType::Regular);
                header.set_mode(0o644);
                header.set_size(body.len() as u64);
                header.set_cksum();
                builder.append_data(&mut header, path, *body).unwrap();
            }
            builder.into_inner().unwrap()
        };

        let run_case = |tag: &str, lower_files: &[(&str, &[u8])], upper_files: &[(&str, &[u8])]| {
            let lower = make_tar(lower_files);
            let upper = make_tar(upper_files);
            let expected_streamed: u64 = lower_files
                .iter()
                .chain(upper_files.iter())
                .filter(|(p, _)| !p.starts_with(".wh."))
                .map(|(_, b)| b.len() as u64)
                .sum();
            let out_path = temp_erofs_path(tag);
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&out_path)
                .unwrap();
            let mut writer = ErofsStreamWriter::new(
                file,
                ErofsBuildOptions {
                    block_size: ErofsBlockSize::Kib4,
                    ..ErofsBuildOptions::default()
                },
            )
            .unwrap();
            writer
                .ingest_oci_layer_squashed(Cursor::new(lower))
                .unwrap();
            writer
                .ingest_oci_layer_squashed(Cursor::new(upper))
                .unwrap();
            let (_f, report) = writer.finish(tag.as_bytes()).unwrap();
            verify_erofs_image(&out_path).unwrap();
            assert_eq!(
                report.unpacked_bytes, expected_streamed,
                "case {tag} must preserve cumulative streamed tar bytes"
            );
            let _ = std::fs::remove_dir_all(out_path.parent().unwrap());
            report
        };

        // 1. Inline-only deletion (no external blocks compacted).
        let r_inline = run_case(
            "unpacked-inline",
            &[("small-del.txt", b"deleted-inline"), ("keep.txt", b"live")],
            &[(".wh.small-del.txt", b"")],
        );
        assert!(r_inline.image_bytes <= 16 * 1024);

        // 2. Shared deduplicated full-block deletion (one copy removed, peer still references block).
        let shared_buf = vec![0x5Au8; 16 * 1024];
        let r_shared = run_case(
            "unpacked-shared",
            &[("shared-a.bin", &shared_buf), ("shared-b.bin", &shared_buf)],
            &[(".wh.shared-a.bin", b"")],
        );
        assert!(r_shared.image_bytes <= 32 * 1024);

        // 3. External full-block deletion triggering physical dead-block compaction.
        let big_dead = vec![0xA5u8; 64 * 1024];
        let r_external = run_case(
            "unpacked-external",
            &[("big-dead.bin", &big_dead), ("keep.txt", b"live")],
            &[(".wh.big-dead.bin", b"")],
        );
        assert!(
            r_external.image_bytes <= 16 * 1024,
            "external dead blocks must still compact even as unpacked_bytes stays cumulative"
        );
    }
}
