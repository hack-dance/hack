//! Pure-Rust 16 KiB-aligned EROFS v1 image builder, reader, and verifier.
//!
//! Produces deterministic, Linux-kernel-compliant EROFS images (`blkszbits = 14`,
//! 16,384-byte blocks matching Apple Silicon host pages 1:1) using a single-pass
//! streaming layout:
//!
//! ```text
//! ┌──────────────────────────┐ Block 0 (16 KiB)
//! │ 0..1024   : zero pad     │
//! │ 1024..1152: superblock   │  magic=0xE0F5E1E2, blkszbits=14, CRC32C checksum
//! │ 1152..16384: zero pad    │
//! ├──────────────────────────┤ Blocks 1 .. dir_start_blk
//! │ Regular file & symlink   │  FLAT_PLAIN, strictly 16 KiB block-aligned;
//! │ payloads (streamed)      │  streamed directly from tar without buffering
//! ├──────────────────────────┤ Blocks dir_start_blk .. meta_blkaddr
//! │ Directory blocks         │  sorted `erofs_dirent` headers + packed names
//! ├──────────────────────────┤ Blocks meta_blkaddr .. total_blocks
//! │ Inode metadata area      │  32B compact / 64B extended inodes + inline xattrs
//! └──────────────────────────┘
//! ```
//!
//! Regular file bytes stream directly from the tar reader into 16 KiB-aligned disk
//! blocks using a fixed 64 KiB I/O buffer so memory usage scales with inode count
//! rather than layer byte size.

use crate::error::StoreError;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// EROFS v1 superblock magic (`EROFS_SUPER_MAGIC_V1`).
pub const EROFS_SUPER_MAGIC_V1: u32 = 0xE0F5_E1E2;
/// Byte offset of `struct erofs_super_block` inside block 0.
pub const EROFS_SUPER_OFFSET: usize = 1024;
/// On-disk size of `struct erofs_super_block`.
pub const EROFS_SUPER_SIZE: usize = 128;
/// Log2 of the 16 KiB EROFS block size (`1 << 14 = 16384`).
pub const EROFS_BLKSZBITS_16K: u8 = 14;
/// 16 KiB block size matching Apple Silicon host page size 1:1.
pub const EROFS_BLOCK_SIZE: usize = 1 << EROFS_BLKSZBITS_16K;
/// Compatible feature flag enabling superblock CRC32C verification.
pub const EROFS_FEATURE_COMPAT_SB_CHKSUM: u32 = 0x0000_0001;
/// Inode slot size in bytes (`1 << EROFS_ISLOTBITS`, `EROFS_ISLOTBITS = 5`).
pub const EROFS_ISLOT_SIZE: usize = 32;
/// On-disk size of `struct erofs_dirent`.
pub const EROFS_DIRENT_SIZE: usize = 12;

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
const STREAM_COPY_BUF_SIZE: usize = 64 * 1024;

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

/// Resource ceilings enforced while ingesting untrusted OCI layer archives or trees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErofsBuildLimits {
    /// Maximum total entries (files, directories, symlinks, whiteouts) per layer.
    pub max_entries: u64,
    /// Maximum byte size of a single regular file.
    pub max_file_bytes: u64,
    /// Maximum cumulative unpacked payload bytes across the entire layer.
    pub max_total_unpacked_bytes: u64,
    /// Maximum raw path length in bytes.
    pub max_path_bytes: usize,
    /// Maximum directory nesting depth.
    pub max_path_depth: usize,
    /// Maximum symlink target length in bytes.
    pub max_symlink_bytes: usize,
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
            limits: ErofsBuildLimits::default(),
            whiteout_mode: WhiteoutMode::OverlayFs,
            volume_name: "hack-erofs".to_owned(),
            deterministic_uuid_seed: None,
        }
    }
}

/// Build statistics returned after finalizing an EROFS image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErofsBuildReport {
    /// Total 16 KiB blocks in the generated EROFS image.
    pub blocks: u32,
    /// Total byte length (`blocks * 16384`).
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErofsHeaderInfo {
    /// Filesystem block size in bytes (always `16384`).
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

/// Full structural verification summary returned by [`verify_erofs_image`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErofsSummary {
    /// Filesystem block size in bytes (always `16384`).
    pub block_size: u32,
    /// Total 16 KiB blocks in the image.
    pub blocks: u32,
    /// Exact on-disk image size in bytes (`blocks * 16384`).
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

/// Directory entry metadata returned by [`list_erofs_dir`].
#[derive(Debug, Clone, PartialEq, Eq)]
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
        components.push(segment.to_owned());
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

/// Streaming single-pass EROFS v1 image writer.
///
/// Writes regular file and symlink payloads directly to 16 KiB-aligned blocks of the
/// target [`File`] as entries arrive, then emits directory blocks, inode metadata, and
/// the CRC32C-verified superblock in [`Self::finish`].
pub struct ErofsStreamWriter {
    file: File,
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
    /// Truncates/rewinds `file` and reserves block 0 (16 KiB) for the superblock.
    pub fn new(mut file: File, options: ErofsBuildOptions) -> Result<Self, StoreError> {
        file.set_len(0)
            .map_err(|e| StoreError::io("failed to truncate EROFS output file", None, e))?;
        file.seek(SeekFrom::Start(0))
            .map_err(|e| StoreError::io("failed to seek EROFS output file", None, e))?;
        let zero_block = [0u8; EROFS_BLOCK_SIZE];
        file.write_all(&zero_block)
            .map_err(|e| StoreError::io("failed to reserve EROFS superblock", None, e))?;

        Ok(Self {
            file,
            options,
            nodes: vec![Node::new_dir(0o755, 0, 0)],
            next_blk: 1,
            entries_seen: 0,
            unpacked_bytes: 0,
            copy_buf: vec![0u8; STREAM_COPY_BUF_SIZE],
        })
    }

    /// Stream every entry of a tar archive directly into 16 KiB-aligned EROFS data blocks.
    pub fn ingest_tar_archive<R: Read>(&mut self, reader: R) -> Result<(), StoreError> {
        let mut archive = tar::Archive::new(reader);
        let entries = archive.entries().map_err(|e| StoreError::Decompression {
            codec: "tar",
            detail: e.to_string(),
        })?;

        for entry_res in entries {
            let mut entry = entry_res.map_err(|e| StoreError::Decompression {
                codec: "tar",
                detail: e.to_string(),
            })?;

            let entry_type = entry.header().entry_type();
            if matches!(
                entry_type,
                tar::EntryType::XHeader
                    | tar::EntryType::XGlobalHeader
                    | tar::EntryType::GNULongName
                    | tar::EntryType::GNULongLink
            ) {
                continue;
            }

            let raw_path_cow = entry.path().map_err(|e| StoreError::UnsafeTarPath {
                raw_path: "<non-utf8>".to_owned(),
                reason: e.to_string(),
            })?;
            let raw_path = raw_path_cow
                .to_str()
                .ok_or_else(|| StoreError::UnsafeTarPath {
                    raw_path: raw_path_cow.to_string_lossy().into_owned(),
                    reason: "path is not valid UTF-8".to_owned(),
                })?
                .to_owned();

            let components = sanitize_tar_path(&raw_path, &self.options.limits)?;

            self.entries_seen = self.entries_seen.saturating_add(1);
            if self.entries_seen > self.options.limits.max_entries {
                return Err(StoreError::LimitExceeded {
                    limit: "max_entries",
                    max: self.options.limits.max_entries,
                    actual: self.entries_seen,
                });
            }

            let mode_perm = (entry.header().mode().unwrap_or(0o644) & 0o7777) as u16;
            let uid = u32::try_from(entry.header().uid().unwrap_or(0)).unwrap_or(0);
            let gid = u32::try_from(entry.header().gid().unwrap_or(0)).unwrap_or(0);

            if components.is_empty() {
                if entry_type.is_dir()
                    && let Some(root) = self.nodes.first_mut()
                {
                    root.mode = S_IFDIR | mode_perm;
                    root.uid = uid;
                    root.gid = gid;
                }
                continue;
            }

            let (parent_id, name) = self.ensure_parent_dirs(&components)?;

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
                    let node_id = self.push_node(Node {
                        mode: S_IFCHR,
                        uid: 0,
                        gid: 0,
                        mtime: 0,
                        kind: NodeKind::Device { rdev: 0 },
                    });
                    self.insert_child(parent_id, target_name.to_owned(), node_id)?;
                    continue;
                }
            }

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
                        let dir_id = self.push_node(Node::new_dir(mode_perm, uid, gid));
                        self.insert_child(parent_id, name, dir_id)?;
                    }
                }
                tar::EntryType::Regular | tar::EntryType::Continuous => {
                    let declared_size = entry.size();
                    if declared_size > self.options.limits.max_file_bytes {
                        return Err(StoreError::LimitExceeded {
                            limit: "max_file_bytes",
                            max: self.options.limits.max_file_bytes,
                            actual: declared_size,
                        });
                    }
                    let (raw_blkaddr, actual_size) =
                        self.stream_payload_blocks(&mut entry, declared_size)?;
                    let node_id = self.push_node(Node {
                        mode: S_IFREG | mode_perm,
                        uid,
                        gid,
                        mtime: 0,
                        kind: NodeKind::RegFile {
                            raw_blkaddr,
                            size: actual_size,
                        },
                    });
                    self.insert_child(parent_id, name, node_id)?;
                }
                tar::EntryType::Symlink => {
                    let target_cow = entry
                        .link_name()
                        .map_err(|e| StoreError::UnsafeTarPath {
                            raw_path: raw_path.clone(),
                            reason: format!("invalid symlink target: {e}"),
                        })?
                        .ok_or_else(|| StoreError::UnsafeTarPath {
                            raw_path: raw_path.clone(),
                            reason: "symlink entry missing target".to_owned(),
                        })?;
                    let target_bytes = target_cow.as_os_str().as_encoded_bytes();
                    if target_bytes.len() > self.options.limits.max_symlink_bytes {
                        return Err(StoreError::LimitExceeded {
                            limit: "max_symlink_bytes",
                            max: self.options.limits.max_symlink_bytes as u64,
                            actual: target_bytes.len() as u64,
                        });
                    }
                    if target_bytes.contains(&0) {
                        return Err(StoreError::UnsafeTarPath {
                            raw_path,
                            reason: "symlink target contains NUL byte".to_owned(),
                        });
                    }
                    let (raw_blkaddr, size) = self.write_slice_blocks(target_bytes)?;
                    let node_id = self.push_node(Node {
                        mode: S_IFLNK | 0o777,
                        uid,
                        gid,
                        mtime: 0,
                        kind: NodeKind::Symlink { raw_blkaddr, size },
                    });
                    self.insert_child(parent_id, name, node_id)?;
                }
                tar::EntryType::Link => {
                    let link_cow = entry
                        .link_name()
                        .map_err(|e| StoreError::UnsafeTarPath {
                            raw_path: raw_path.clone(),
                            reason: format!("invalid hardlink target: {e}"),
                        })?
                        .ok_or_else(|| StoreError::UnsafeTarPath {
                            raw_path: raw_path.clone(),
                            reason: "hardlink entry missing target".to_owned(),
                        })?;
                    let link_str = link_cow.to_str().ok_or_else(|| StoreError::UnsafeTarPath {
                        raw_path: link_cow.to_string_lossy().into_owned(),
                        reason: "hardlink target is not valid UTF-8".to_owned(),
                    })?;
                    let target_components = sanitize_tar_path(link_str, &self.options.limits)?;
                    let target_id = self.resolve_path(&target_components).ok_or_else(|| {
                        StoreError::UnsafeTarPath {
                            raw_path: raw_path.clone(),
                            reason: format!("hardlink target '{link_str}' does not exist in layer"),
                        }
                    })?;
                    if self.nodes[target_id].is_dir() {
                        return Err(StoreError::UnsafeTarPath {
                            raw_path,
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
                    });
                    self.insert_child(parent_id, name, node_id)?;
                }
                tar::EntryType::Fifo => {
                    let node_id = self.push_node(Node {
                        mode: S_IFIFO | mode_perm,
                        uid,
                        gid,
                        mtime: 0,
                        kind: NodeKind::Fifo,
                    });
                    self.insert_child(parent_id, name, node_id)?;
                }
                _ => {
                    // Ignore unknown/vendor extension tar entry types safely.
                }
            }
        }

        Ok(())
    }

    /// Finalize the EROFS image by writing directory blocks, inode metadata blocks, and
    /// the CRC32C-protected superblock at byte offset 1024.
    ///
    /// `uuid_seed` is hashed into the deterministic 128-bit superblock UUID (if
    /// `options.deterministic_uuid_seed` was not explicitly set).
    pub fn finish(mut self, uuid_seed: &[u8]) -> Result<(File, ErofsBuildReport), StoreError> {
        let seed = self
            .options
            .deterministic_uuid_seed
            .as_deref()
            .unwrap_or(uuid_seed);
        let uuid = derive_erofs_uuid(seed);

        // 1. Collect all reachable nodes in deterministic tree order & compute nlinks.
        let mut order: Vec<usize> = Vec::new();
        let mut visited: BTreeSet<usize> = BTreeSet::new();
        let mut nlinks: BTreeMap<usize, u32> = BTreeMap::new();
        let mut parents: BTreeMap<usize, usize> = BTreeMap::new();
        parents.insert(0, 0);
        self.collect_reachable(0, &mut order, &mut visited, &mut nlinks, &mut parents);

        // 2. Assign deterministic EROFS inode slot numbers (`nid >= 1`, starting at slot 1
        //    so slot 0 is reserved zero padding and no inode ever has `nid == 0`).
        //    Also ensure no inode + inline xattr straddles a 16 KiB block boundary.
        let slots_per_block = (EROFS_BLOCK_SIZE / EROFS_ISLOT_SIZE) as u64;
        let mut nids: BTreeMap<usize, u64> = BTreeMap::new();
        let mut next_slot: u64 = 1;
        for &node_id in &order {
            let nlink = *nlinks.get(&node_id).unwrap_or(&1);
            let slots_needed = self.nodes[node_id].metadata_slots(nlink);
            let slot_in_block = next_slot % slots_per_block;
            if slot_in_block + slots_needed > slots_per_block {
                next_slot += slots_per_block - slot_in_block;
            }
            nids.insert(node_id, next_slot);
            next_slot += slots_needed;
        }

        let root_nid = u16::try_from(*nids.get(&0).unwrap_or(&1))
            .map_err(|_| StoreError::invalid_erofs(None, "root_nid exceeded u16 range"))?;

        // 3. Write all directory blocks starting at `self.next_blk`.
        for &node_id in &order {
            let children_snapshot = match &self.nodes[node_id].kind {
                NodeKind::Dir { children, .. } => children.clone(),
                _ => continue,
            };

            let self_nid = *nids.get(&node_id).unwrap_or(&1);
            let parent_node_id = *parents.get(&node_id).unwrap_or(&0);
            let parent_nid = *nids.get(&parent_node_id).unwrap_or(&1);

            let mut entries: Vec<(String, u64, u8)> =
                Vec::with_capacity(children_snapshot.len() + 2);
            entries.push((".".to_owned(), self_nid, EROFS_FT_DIR));
            entries.push(("..".to_owned(), parent_nid, EROFS_FT_DIR));
            for (name, child_id) in children_snapshot {
                let child_nid = *nids.get(&child_id).unwrap_or(&1);
                let child_ft = self.nodes[child_id].file_type();
                entries.push((name, child_nid, child_ft));
            }
            entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

            let dir_start_blk = self.next_blk;
            let dir_size = self.write_directory_blocks(&entries)?;
            if let NodeKind::Dir {
                raw_blkaddr, size, ..
            } = &mut self.nodes[node_id].kind
            {
                *raw_blkaddr = dir_start_blk;
                *size = dir_size;
            }
        }

        // 4. Write the inode metadata area starting at `meta_blkaddr = self.next_blk`.
        let meta_blkaddr = self.next_blk;
        let total_meta_bytes = (next_slot as usize) * EROFS_ISLOT_SIZE;
        let meta_blocks = total_meta_bytes.div_ceil(EROFS_BLOCK_SIZE);
        let padded_meta_bytes = meta_blocks * EROFS_BLOCK_SIZE;
        let mut meta_buf = vec![0u8; padded_meta_bytes];

        for &node_id in &order {
            let nid = *nids.get(&node_id).unwrap_or(&1);
            let offset = (nid as usize) * EROFS_ISLOT_SIZE;
            let nlink = *nlinks.get(&node_id).unwrap_or(&1);
            encode_inode(&self.nodes[node_id], nid, nlink, &mut meta_buf[offset..])?;
        }

        self.file
            .write_all(&meta_buf)
            .map_err(|e| StoreError::io("failed to write EROFS metadata blocks", None, e))?;
        self.advance_blocks(u32::try_from(meta_blocks).map_err(|_| {
            StoreError::invalid_erofs(None, "metadata block count overflowed u32")
        })?)?;

        let total_blocks = self.next_blk;
        let inos = order.len() as u64;

        // 5. Build and write the 128-byte superblock at offset 1024 of block 0, with CRC32C.
        let mut block0 = [0u8; EROFS_BLOCK_SIZE];
        let sb = &mut block0[EROFS_SUPER_OFFSET..EROFS_SUPER_OFFSET + EROFS_SUPER_SIZE];
        sb[0..4].copy_from_slice(&EROFS_SUPER_MAGIC_V1.to_le_bytes());
        // checksum at 4..8 stays 0 while computing CRC32C
        sb[8..12].copy_from_slice(&EROFS_FEATURE_COMPAT_SB_CHKSUM.to_le_bytes());
        sb[12] = EROFS_BLKSZBITS_16K;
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

        let checksum = erofs_crc32c(0xFFFF_FFFF, &block0[EROFS_SUPER_OFFSET..EROFS_BLOCK_SIZE]);
        block0[EROFS_SUPER_OFFSET + 4..EROFS_SUPER_OFFSET + 8]
            .copy_from_slice(&checksum.to_le_bytes());

        self.file
            .seek(SeekFrom::Start(0))
            .map_err(|e| StoreError::io("failed to seek to EROFS block 0", None, e))?;
        self.file
            .write_all(&block0)
            .map_err(|e| StoreError::io("failed to write EROFS superblock", None, e))?;
        self.file
            .flush()
            .map_err(|e| StoreError::io("failed to flush EROFS image", None, e))?;

        let report = ErofsBuildReport {
            blocks: total_blocks,
            image_bytes: u64::from(total_blocks) * (EROFS_BLOCK_SIZE as u64),
            unpacked_bytes: self.unpacked_bytes,
            inos,
            root_nid,
            meta_blkaddr,
            checksum,
            uuid,
        };
        Ok((self.file, report))
    }

    fn push_node(&mut self, node: Node) -> usize {
        let id = self.nodes.len();
        self.nodes.push(node);
        id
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

    fn ensure_parent_dirs(&mut self, components: &[String]) -> Result<(usize, String), StoreError> {
        let mut current = 0usize;
        let (last, parents) = components
            .split_last()
            .ok_or_else(|| StoreError::invalid_erofs(None, "empty path components"))?;

        for segment in parents {
            let next_id = if let Some(existing) = self.lookup_child(current, segment) {
                if self.nodes[existing].is_dir() {
                    existing
                } else {
                    let dir_id = self.push_node(Node::new_dir(0o755, 0, 0));
                    self.insert_child(current, segment.clone(), dir_id)?;
                    dir_id
                }
            } else {
                let dir_id = self.push_node(Node::new_dir(0o755, 0, 0));
                self.insert_child(current, segment.clone(), dir_id)?;
                dir_id
            };
            current = next_id;
        }

        Ok((current, last.clone()))
    }

    fn resolve_path(&self, components: &[String]) -> Option<usize> {
        let mut current = 0usize;
        for segment in components {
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
            self.file
                .write_all(&self.copy_buf[..n])
                .map_err(|e| StoreError::io("failed writing EROFS file data block", None, e))?;
        }

        if written == 0 {
            return Ok((0, 0));
        }

        let rem = (written as usize) % EROFS_BLOCK_SIZE;
        if rem != 0 {
            let pad = EROFS_BLOCK_SIZE - rem;
            let zeros = [0u8; EROFS_BLOCK_SIZE];
            self.file
                .write_all(&zeros[..pad])
                .map_err(|e| StoreError::io("failed padding EROFS data block", None, e))?;
        }

        let blocks = written.div_ceil(EROFS_BLOCK_SIZE as u64);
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
        let start_blk = self.next_blk;
        self.file
            .write_all(bytes)
            .map_err(|e| StoreError::io("failed writing EROFS payload block", None, e))?;
        let rem = bytes.len() % EROFS_BLOCK_SIZE;
        if rem != 0 {
            let zeros = [0u8; EROFS_BLOCK_SIZE];
            self.file
                .write_all(&zeros[..EROFS_BLOCK_SIZE - rem])
                .map_err(|e| StoreError::io("failed padding EROFS payload block", None, e))?;
        }
        let blocks = bytes.len().div_ceil(EROFS_BLOCK_SIZE);
        self.advance_blocks(
            u32::try_from(blocks).map_err(|_| {
                StoreError::invalid_erofs(None, "payload block count overflowed u32")
            })?,
        )?;
        Ok((start_blk, len))
    }

    fn write_directory_blocks(&mut self, entries: &[(String, u64, u8)]) -> Result<u64, StoreError> {
        let mut chunks: Vec<&[(String, u64, u8)]> = Vec::new();
        let mut start = 0usize;
        while start < entries.len() {
            let mut end = start;
            let mut used = 0usize;
            while end < entries.len() {
                let entry_cost = EROFS_DIRENT_SIZE + entries[end].0.len();
                if used + entry_cost > EROFS_BLOCK_SIZE {
                    break;
                }
                used += entry_cost;
                end += 1;
            }
            if end == start {
                return Err(StoreError::invalid_erofs(
                    None,
                    "single directory entry exceeded 16 KiB block size",
                ));
            }
            chunks.push(&entries[start..end]);
            start = end;
        }

        let mut last_used = 0usize;
        for chunk in &chunks {
            let mut block = [0u8; EROFS_BLOCK_SIZE];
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
            last_used = nameoff;
            self.file
                .write_all(&block)
                .map_err(|e| StoreError::io("failed writing EROFS directory block", None, e))?;
            self.advance_blocks(1)?;
        }

        let num_blocks = chunks.len();
        let total_size = if num_blocks == 0 {
            0
        } else {
            ((num_blocks - 1) * EROFS_BLOCK_SIZE + last_used) as u64
        };
        Ok(total_size)
    }

    fn advance_blocks(&mut self, count: u32) -> Result<(), StoreError> {
        self.next_blk = self.next_blk.checked_add(count).ok_or_else(|| {
            StoreError::invalid_erofs(None, "EROFS total block count overflowed u32")
        })?;
        Ok(())
    }

    fn collect_reachable(
        &self,
        node_id: usize,
        order: &mut Vec<usize>,
        visited: &mut BTreeSet<usize>,
        nlinks: &mut BTreeMap<usize, u32>,
        parents: &mut BTreeMap<usize, usize>,
    ) {
        if !visited.insert(node_id) {
            // Hardlink to an already-visited non-directory node: just bump nlink.
            *nlinks.entry(node_id).or_insert(0) += 1;
            return;
        }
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
                nlinks.insert(node_id, 2u32.saturating_add(subdir_count));

                for &child_id in children.values() {
                    if self.nodes[child_id].is_dir() {
                        parents.insert(child_id, node_id);
                    }
                    self.collect_reachable(child_id, order, visited, nlinks, parents);
                }
            }
            _ => {
                *nlinks.entry(node_id).or_insert(0) += 1;
            }
        }
    }
}

/// In-memory filesystem tree builder for constructing deterministic 16 KiB-aligned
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

    /// Materialize the tree as a deterministic 16 KiB-aligned EROFS image at `output_path`.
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

            let components = sanitize_tar_path(path, &writer.options.limits)?;
            let (parent_id, name) = writer.ensure_parent_dirs(&components)?;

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
                        let id = writer.push_node(node);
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
                    });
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
                    });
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
                    });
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

/// Build a 16 KiB-aligned EROFS image directly from an uncompressed tar stream.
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

    let mut hashing = HashingStreamReader::new(tar_reader);
    let mut writer = ErofsStreamWriter::new(file, options.clone())?;
    writer.ingest_tar_archive(&mut hashing)?;
    hashing.drain_to_eof()?;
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
/// Reads only block 0 (16 KiB) and verifies magic, `blkszbits == 14`, CRC32C checksum,
/// total block alignment, and `meta_blkaddr`/`root_nid` bounds.
pub fn verify_erofs_header(path: &Path) -> Result<ErofsHeaderInfo, StoreError> {
    let mut file = File::open(path)
        .map_err(|e| StoreError::io("failed to open EROFS image", Some(path.to_path_buf()), e))?;
    let file_len = file
        .metadata()
        .map_err(|e| StoreError::io("failed to stat EROFS image", Some(path.to_path_buf()), e))?
        .len();
    verify_erofs_header_from_file(&mut file, file_len, Some(path))
}

fn verify_erofs_header_from_file(
    file: &mut File,
    file_len: u64,
    path: Option<&Path>,
) -> Result<ErofsHeaderInfo, StoreError> {
    let path_buf = path.map(Path::to_path_buf);
    if file_len < EROFS_BLOCK_SIZE as u64 {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!("image too small: {file_len} bytes (min {EROFS_BLOCK_SIZE})"),
        ));
    }
    if !file_len.is_multiple_of(EROFS_BLOCK_SIZE as u64) {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!("image size {file_len} is not a multiple of 16 KiB ({EROFS_BLOCK_SIZE})"),
        ));
    }

    file.seek(SeekFrom::Start(0))
        .map_err(|e| StoreError::io("failed to seek EROFS block 0", path_buf.clone(), e))?;
    let mut block0 = [0u8; EROFS_BLOCK_SIZE];
    file.read_exact(&mut block0)
        .map_err(|e| StoreError::io("failed to read EROFS block 0", path_buf.clone(), e))?;

    let sb = &block0[EROFS_SUPER_OFFSET..EROFS_SUPER_OFFSET + EROFS_SUPER_SIZE];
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

    if blkszbits != EROFS_BLKSZBITS_16K {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!("unexpected blkszbits {blkszbits}, expected {EROFS_BLKSZBITS_16K} (16 KiB)"),
        ));
    }
    if (feature_compat & EROFS_FEATURE_COMPAT_SB_CHKSUM) == 0 {
        return Err(StoreError::invalid_erofs(
            path_buf,
            "missing EROFS_FEATURE_COMPAT_SB_CHKSUM feature bit",
        ));
    }

    let mut check_region = block0[EROFS_SUPER_OFFSET..EROFS_BLOCK_SIZE].to_vec();
    check_region[4..8].copy_from_slice(&[0u8; 4]);
    let computed_checksum = erofs_crc32c(0xFFFF_FFFF, &check_region);
    if computed_checksum != stored_checksum {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!(
                "superblock CRC32C mismatch: stored 0x{stored_checksum:08x}, computed 0x{computed_checksum:08x}"
            ),
        ));
    }

    let expected_bytes = u64::from(blocks) * (EROFS_BLOCK_SIZE as u64);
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
        block_size: EROFS_BLOCK_SIZE as u32,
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

/// Thoroughly verify an EROFS image on disk: magic, 16 KiB block size, CRC32C superblock
/// checksum, root inode, every reachable inode, inline xattrs, block bounds, and sorted
/// directory traversal integrity.
pub fn verify_erofs_image(path: &Path) -> Result<ErofsSummary, StoreError> {
    let mut file = File::open(path)
        .map_err(|e| StoreError::io("failed to open EROFS image", Some(path.to_path_buf()), e))?;
    let file_len = file
        .metadata()
        .map_err(|e| StoreError::io("failed to stat EROFS image", Some(path.to_path_buf()), e))?
        .len();
    let header = verify_erofs_header_from_file(&mut file, file_len, Some(path))?;

    let root_nid_u64 = u64::from(header.root_nid);
    let root_inode = read_inode(&mut file, &header, root_nid_u64, Some(path))?;
    if (root_inode.mode & S_IFMT) != S_IFDIR {
        return Err(StoreError::invalid_erofs(
            Some(path.to_path_buf()),
            format!("root inode nid={} is not a directory", header.root_nid),
        ));
    }

    let mut visited_inodes: BTreeSet<u64> = BTreeSet::new();
    let mut visited_dirs: BTreeSet<u64> = BTreeSet::new();
    let mut stack: Vec<(u64, u64)> = vec![(root_nid_u64, root_nid_u64)];

    let mut regular_files = 0u64;
    let mut directories = 0u64;
    let mut symlinks = 0u64;
    let mut whiteouts = 0u64;
    let mut opaque_dirs = 0u64;
    let mut total_file_bytes = 0u64;

    while let Some((dir_nid, expected_parent_nid)) = stack.pop() {
        if !visited_dirs.insert(dir_nid) {
            return Err(StoreError::invalid_erofs(
                Some(path.to_path_buf()),
                format!("directory cycle detected at nid={dir_nid}"),
            ));
        }
        let dir_inode = read_inode(&mut file, &header, dir_nid, Some(path))?;
        if (dir_inode.mode & S_IFMT) != S_IFDIR {
            return Err(StoreError::invalid_erofs(
                Some(path.to_path_buf()),
                format!("expected directory at nid={dir_nid}"),
            ));
        }

        if visited_inodes.insert(dir_nid) {
            directories += 1;
            if dir_inode.is_opaque {
                opaque_dirs += 1;
            }
        }

        let entries = read_dir_entries(&mut file, &header, &dir_inode, Some(path))?;
        let mut saw_dot = false;
        let mut saw_dotdot = false;

        for entry in entries {
            if entry.name == "." {
                if entry.nid != dir_nid || entry.file_type != EROFS_FT_DIR {
                    return Err(StoreError::invalid_erofs(
                        Some(path.to_path_buf()),
                        format!("invalid '.' entry in directory nid={dir_nid}"),
                    ));
                }
                saw_dot = true;
                continue;
            }
            if entry.name == ".." {
                if entry.nid != expected_parent_nid || entry.file_type != EROFS_FT_DIR {
                    return Err(StoreError::invalid_erofs(
                        Some(path.to_path_buf()),
                        format!(
                            "invalid '..' entry in directory nid={dir_nid}: expected {expected_parent_nid}, got {}",
                            entry.nid
                        ),
                    ));
                }
                saw_dotdot = true;
                continue;
            }

            let child_inode = read_inode(&mut file, &header, entry.nid, Some(path))?;
            let expected_ft = mode_to_file_type(child_inode.mode);
            if entry.file_type != expected_ft {
                return Err(StoreError::invalid_erofs(
                    Some(path.to_path_buf()),
                    format!(
                        "dirent '{}' file_type {} does not match inode mode 0o{:o}",
                        entry.name, entry.file_type, child_inode.mode
                    ),
                ));
            }

            match child_inode.mode & S_IFMT {
                S_IFDIR => {
                    stack.push((entry.nid, dir_nid));
                }
                S_IFREG => {
                    if visited_inodes.insert(entry.nid) {
                        regular_files += 1;
                        total_file_bytes = total_file_bytes.saturating_add(child_inode.size);
                    }
                }
                S_IFLNK => {
                    if visited_inodes.insert(entry.nid) {
                        symlinks += 1;
                    }
                }
                S_IFCHR => {
                    if visited_inodes.insert(entry.nid) && child_inode.raw_blkaddr_or_rdev == 0 {
                        whiteouts += 1;
                    }
                }
                _ => {
                    visited_inodes.insert(entry.nid);
                }
            }
        }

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

/// Read the complete payload bytes of a regular file or symlink target inside an EROFS image.
pub fn read_erofs_file(path: &Path, entry_path: &str) -> Result<Vec<u8>, StoreError> {
    let mut file = File::open(path)
        .map_err(|e| StoreError::io("failed to open EROFS image", Some(path.to_path_buf()), e))?;
    let file_len = file
        .metadata()
        .map_err(|e| StoreError::io("failed to stat EROFS image", Some(path.to_path_buf()), e))?
        .len();
    let header = verify_erofs_header_from_file(&mut file, file_len, Some(path))?;

    let components = sanitize_tar_path(entry_path, &ErofsBuildLimits::default())?;
    let target_nid =
        resolve_erofs_nid(&mut file, &header, &components, Some(path))?.ok_or_else(|| {
            StoreError::EntryNotFound {
                entry_path: entry_path.to_owned(),
            }
        })?;
    let inode = read_inode(&mut file, &header, target_nid, Some(path))?;
    if !matches!(inode.mode & S_IFMT, S_IFREG | S_IFLNK) {
        return Err(StoreError::EntryNotFound {
            entry_path: entry_path.to_owned(),
        });
    }
    read_flat_plain_payload(&mut file, &header, &inode, Some(path))
}

/// List sorted directory entries for `dir_path` (use `""` or `"."` for root) inside an EROFS image.
pub fn list_erofs_dir(path: &Path, dir_path: &str) -> Result<Vec<ErofsDirEntry>, StoreError> {
    let mut file = File::open(path)
        .map_err(|e| StoreError::io("failed to open EROFS image", Some(path.to_path_buf()), e))?;
    let file_len = file
        .metadata()
        .map_err(|e| StoreError::io("failed to stat EROFS image", Some(path.to_path_buf()), e))?
        .len();
    let header = verify_erofs_header_from_file(&mut file, file_len, Some(path))?;

    let components = sanitize_tar_path(dir_path, &ErofsBuildLimits::default())?;
    let dir_nid =
        resolve_erofs_nid(&mut file, &header, &components, Some(path))?.ok_or_else(|| {
            StoreError::EntryNotFound {
                entry_path: dir_path.to_owned(),
            }
        })?;
    let inode = read_inode(&mut file, &header, dir_nid, Some(path))?;
    if (inode.mode & S_IFMT) != S_IFDIR {
        return Err(StoreError::EntryNotFound {
            entry_path: dir_path.to_owned(),
        });
    }
    read_dir_entries(&mut file, &header, &inode, Some(path))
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
) -> Result<DecodedInode, StoreError> {
    let path_buf = path.map(Path::to_path_buf);
    let meta_base = u64::from(header.meta_blkaddr) * (EROFS_BLOCK_SIZE as u64);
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
        let nblocks = size.div_ceil(EROFS_BLOCK_SIZE as u64);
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

fn read_dir_entries(
    file: &mut File,
    header: &ErofsHeaderInfo,
    dir_inode: &DecodedInode,
    path: Option<&Path>,
) -> Result<Vec<ErofsDirEntry>, StoreError> {
    let path_buf = path.map(Path::to_path_buf);
    if dir_inode.size == 0 {
        return Err(StoreError::invalid_erofs(
            path_buf,
            "directory inode has zero size (missing '.' and '..')",
        ));
    }

    let nblocks = dir_inode.size.div_ceil(EROFS_BLOCK_SIZE as u64);
    let mut all_entries = Vec::new();
    let mut prev_name: Option<Vec<u8>> = None;
    let mut block = [0u8; EROFS_BLOCK_SIZE];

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
        let offset = phys_blk * (EROFS_BLOCK_SIZE as u64);
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| StoreError::io("failed to seek EROFS dir block", path_buf.clone(), e))?;
        file.read_exact(&mut block)
            .map_err(|e| StoreError::io("failed to read EROFS dir block", path_buf.clone(), e))?;

        let remaining = dir_inode.size - blk_idx * (EROFS_BLOCK_SIZE as u64);
        let maxsize =
            usize::try_from(remaining.min(EROFS_BLOCK_SIZE as u64)).unwrap_or(EROFS_BLOCK_SIZE);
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

            let name = String::from_utf8(trimmed.to_vec()).map_err(|_| {
                StoreError::invalid_erofs(path_buf.clone(), "non-UTF-8 directory entry name")
            })?;
            all_entries.push(ErofsDirEntry {
                name,
                nid,
                file_type,
            });
        }
    }

    Ok(all_entries)
}

fn resolve_erofs_nid(
    file: &mut File,
    header: &ErofsHeaderInfo,
    components: &[String],
    path: Option<&Path>,
) -> Result<Option<u64>, StoreError> {
    let mut current_nid = u64::from(header.root_nid);
    for segment in components {
        let inode = read_inode(file, header, current_nid, path)?;
        if (inode.mode & S_IFMT) != S_IFDIR {
            return Ok(None);
        }
        let entries = read_dir_entries(file, header, &inode, path)?;
        let Some(found) = entries.into_iter().find(|e| &e.name == segment) else {
            return Ok(None);
        };
        current_nid = found.nid;
    }
    Ok(Some(current_nid))
}

fn read_flat_plain_payload(
    file: &mut File,
    header: &ErofsHeaderInfo,
    inode: &DecodedInode,
    path: Option<&Path>,
) -> Result<Vec<u8>, StoreError> {
    if inode.size == 0 {
        return Ok(Vec::new());
    }
    let path_buf = path.map(Path::to_path_buf);
    let size = usize::try_from(inode.size).map_err(|_| {
        StoreError::invalid_erofs(path_buf.clone(), "payload exceeds addressable memory")
    })?;
    let start = u64::from(inode.raw_blkaddr_or_rdev) * (EROFS_BLOCK_SIZE as u64);
    if start.saturating_add(inode.size) > header.image_bytes {
        return Err(StoreError::invalid_erofs(
            path_buf,
            "file payload extends beyond image bounds",
        ));
    }
    file.seek(SeekFrom::Start(start))
        .map_err(|e| StoreError::io("failed to seek EROFS payload", path_buf.clone(), e))?;
    let mut buf = vec![0u8; size];
    file.read_exact(&mut buf)
        .map_err(|e| StoreError::io("failed to read EROFS payload", path_buf, e))?;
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
