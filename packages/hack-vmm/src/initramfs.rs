//! Pure-Rust SVR4 `070701` (`newc`) CPIO initramfs builder, atomic publisher,
//! and structural verifier.
//!
//! Zero external binaries (`cpio`, `gzip`, `find`) are invoked. Output archives
//! are 100% deterministic (sequential inode numbering starting at `1`, `uid = 0`,
//! `gid = 0`, `mtime = 0`, deterministic gzip header with `mtime = 0` and Unix
//! OS byte `3`) and published atomically via sibling temp-file write +
//! `sync_all` + `rename`.

use crate::VmmError;
use flate2::{Compression, GzBuilder, read::GzDecoder};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// SVR4 portable ASCII `newc` magic header bytes (`"070701"`).
pub const NEWC_MAGIC: &[u8; 6] = b"070701";
/// Fixed ASCII header size of an SVR4 `newc` entry (`110` bytes).
pub const NEWC_HEADER_LEN: usize = 110;
/// Sentinel entry name terminating every valid `newc` CPIO archive.
pub const CPIO_TRAILER_NAME: &str = "TRAILER!!!";
/// Standard CPIO archive block alignment size (`512` bytes).
pub const CPIO_BLOCK_SIZE: usize = 512;

/// POSIX file-type bitmask (`S_IFMT`).
const S_IFMT: u32 = 0o170_000;
/// POSIX directory file-type bits (`S_IFDIR`).
pub const S_IFDIR: u32 = 0o040_000;
/// POSIX regular-file type bits (`S_IFREG`).
pub const S_IFREG: u32 = 0o100_000;

/// Maximum accepted `hack-vm-agent` binary size (`128 MiB`).
pub const MAX_AGENT_BINARY_BYTES: usize = 128 * 1024 * 1024;
/// Maximum decompressed initramfs size inspected by [`verify_newc_cpio`] (`256 MiB`).
pub const MAX_DECOMPRESSED_INITRAMFS_BYTES: usize = 256 * 1024 * 1024;
/// Maximum total uncompressed archive size produced by [`InitramfsBuilder`] (`256 MiB`).
pub const MAX_INITRAMFS_BYTES: usize = MAX_DECOMPRESSED_INITRAMFS_BYTES;
/// Maximum path length for a single CPIO entry (`4096` bytes).
pub const MAX_CPIO_PATH_BYTES: usize = 4096;
/// Maximum accepted owner token byte length (`4096` bytes).
pub const MAX_OWNER_TOKEN_BYTES: usize = 4096;
/// Maximum entries permitted in a single initramfs archive.
pub const MAX_INITRAMFS_ENTRIES: usize = 4096;

/// Canonical guest owner token path read by `hack-vm-agent` (`CAP_BOOTSTRAP`
/// `VerifyOwner`, matching `hack_vm_agent::bootstrap::DEFAULT_OWNER_TOKEN_PATH`).
///
/// Embedded at [`INITRAMFS_OWNER_TOKEN_ENTRY`] (`0o100600`) inside initramfs
/// archives so initramfs-only guests verify the token directly; guests that
/// mount a persistent `/storage` volume override it naturally via mount precedence.
pub const GUEST_OWNER_TOKEN_PATH: &str = "/storage/.hack-local-owner";
/// Archive-relative CPIO entry path for [`GUEST_OWNER_TOKEN_PATH`].
pub const INITRAMFS_OWNER_TOKEN_ENTRY: &str = "storage/.hack-local-owner";

/// Essential root directories created in every Hack microVM initramfs with
/// strict non-world-writable modes (`run` and `storage` are `0o700`).
pub const ESSENTIAL_ROOT_DIRS: &[(&str, u32)] = &[
    ("dev", S_IFDIR | 0o755),
    ("proc", S_IFDIR | 0o555),
    ("sys", S_IFDIR | 0o555),
    ("run", S_IFDIR | 0o700),
    ("mnt", S_IFDIR | 0o755),
    ("storage", S_IFDIR | 0o700),
    ("etc", S_IFDIR | 0o755),
];

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Input specification for [`InitramfsBuilder::build_agent_initramfs`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInitramfsSpec {
    /// Host path to the static Linux `hack-vm-agent` binary packaged as `/init`.
    pub agent_binary_path: PathBuf,
    /// Optional owner token written to `/storage/.hack-local-owner` (`0o100600`).
    #[serde(default)]
    pub owner_token: Option<String>,
    /// Compress the final archive with deterministic gzip (`.cpio.gz`).
    #[serde(default)]
    pub gzip: bool,
    /// Pad the uncompressed CPIO archive to a 512-byte CPIO block boundary.
    #[serde(default = "default_true")]
    pub block_pad_512: bool,
    /// Maximum allowed agent binary size in bytes (defaults to [`MAX_AGENT_BINARY_BYTES`]).
    #[serde(default = "default_max_agent_bytes")]
    pub max_agent_bytes: usize,
}

fn default_true() -> bool {
    true
}

fn default_max_agent_bytes() -> usize {
    MAX_AGENT_BINARY_BYTES
}

impl AgentInitramfsSpec {
    /// Create a new [`AgentInitramfsSpec`] with sensible defaults (`gzip = false`,
    /// `block_pad_512 = true`, `max_agent_bytes = MAX_AGENT_BINARY_BYTES`).
    pub fn new(agent_binary_path: impl Into<PathBuf>) -> Self {
        Self {
            agent_binary_path: agent_binary_path.into(),
            owner_token: None,
            gzip: false,
            block_pad_512: true,
            max_agent_bytes: MAX_AGENT_BINARY_BYTES,
        }
    }

    /// Embed an owner token at `/storage/.hack-local-owner` with mode `0o100600`.
    pub fn with_owner_token(mut self, token: impl Into<String>) -> Self {
        self.owner_token = Some(token.into());
        self
    }

    /// Enable or disable deterministic gzip compression (`.cpio.gz`).
    pub const fn with_gzip(mut self, gzip: bool) -> Self {
        self.gzip = gzip;
        self
    }

    /// Enable or disable 512-byte CPIO block padding after `TRAILER!!!`.
    pub const fn with_block_pad_512(mut self, enabled: bool) -> Self {
        self.block_pad_512 = enabled;
        self
    }

    /// Override the upper bound on `agent_binary_path` size (must be `1..=MAX_AGENT_BINARY_BYTES`).
    pub const fn with_max_agent_bytes(mut self, max_bytes: usize) -> Self {
        self.max_agent_bytes = max_bytes;
        self
    }
}

/// Verified metadata for a single non-trailer entry inside an SVR4 `newc` CPIO archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpioEntryInfo {
    /// Archive-relative entry path (e.g. `"init"`, `"storage/.hack-local-owner"`).
    pub path: String,
    /// Full POSIX mode bits including file type (e.g. `0o100755`, `0o040755`).
    pub mode: u32,
    /// Deterministic inode number stored in the `newc` header.
    pub ino: u32,
    /// Payload size in bytes (`0` for directories).
    pub size: u32,
    /// True when `(mode & S_IFMT) == S_IFDIR`.
    pub is_dir: bool,
    /// True when `(mode & S_IFMT) == S_IFREG`.
    pub is_file: bool,
}

/// Structured build receipt returned by [`build_agent_initramfs`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitramfsReport {
    /// Final published output path on disk.
    pub output_path: PathBuf,
    /// True when the published artifact is gzip-compressed.
    pub gzip: bool,
    /// Uncompressed SVR4 `newc` CPIO byte length.
    pub raw_bytes: usize,
    /// Exact byte length written to `output_path`.
    pub written_bytes: usize,
    /// Lowercase hex SHA-256 digest of the exact published bytes on disk.
    pub sha256_hex: String,
    /// Lowercase hex SHA-256 digest of the uncompressed `newc` CPIO stream.
    pub raw_sha256_hex: String,
    /// Number of non-trailer entries packaged in the archive.
    pub entry_count: usize,
    /// True when `/storage/.hack-local-owner` was packaged.
    pub has_owner_token: bool,
    /// Verified entry table in archive order.
    pub entries: Vec<CpioEntryInfo>,
}

/// Pure-Rust builder for deterministic SVR4 `070701` (`newc`) CPIO archives.
#[derive(Debug, Clone)]
pub struct InitramfsBuilder {
    buf: Vec<u8>,
    next_ino: u32,
    seen_paths: BTreeSet<String>,
    block_pad_512: bool,
    max_archive_bytes: usize,
}

impl Default for InitramfsBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl InitramfsBuilder {
    /// Create an empty [`InitramfsBuilder`] with deterministic inode allocation
    /// starting at `1`, 512-byte trailing block padding enabled, and an
    /// archive-wide size ceiling of [`MAX_INITRAMFS_BYTES`].
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            next_ino: 1,
            seen_paths: BTreeSet::new(),
            block_pad_512: true,
            max_archive_bytes: MAX_INITRAMFS_BYTES,
        }
    }

    /// Control whether [`Self::finish`] pads the archive to a 512-byte CPIO
    /// block boundary after the 4-byte-aligned `TRAILER!!!` record.
    pub const fn with_block_pad_512(mut self, enabled: bool) -> Self {
        self.block_pad_512 = enabled;
        self
    }

    /// Override the archive-wide uncompressed byte ceiling (including entry
    /// headers, payloads, 4-byte alignment, `TRAILER!!!`, and optional 512-byte
    /// trailing block padding). Must be in `1..=MAX_INITRAMFS_BYTES`.
    pub fn with_max_archive_bytes(mut self, max_bytes: usize) -> Result<Self, VmmError> {
        if max_bytes == 0 || max_bytes > MAX_INITRAMFS_BYTES {
            return Err(VmmError::invalid_input(
                "max_archive_bytes",
                format!("must be between 1 and {MAX_INITRAMFS_BYTES} bytes"),
            ));
        }
        let current_final = finalized_archive_len(self.buf.len(), self.block_pad_512)
            .ok_or_else(|| VmmError::initramfs("sizing CPIO archive", "archive size overflowed"))?;
        if current_final > max_bytes {
            return Err(VmmError::initramfs(
                "configuring archive byte limit",
                format!("current archive size {current_final} already exceeds limit {max_bytes}"),
            ));
        }
        self.max_archive_bytes = max_bytes;
        Ok(self)
    }

    /// Append a directory entry to the archive with POSIX mode `mode`.
    ///
    /// If `mode` omits file-type bits (`mode & 0o170000 == 0`), [`S_IFDIR`] is
    /// automatically applied. Rejects empty, oversized, duplicate, or traversal
    /// paths.
    pub fn add_dir(&mut self, path: &str, mode: u32) -> Result<&mut Self, VmmError> {
        let normalized = normalize_cpio_path(path)?;
        let full_mode = if (mode & S_IFMT) == 0 {
            S_IFDIR | (mode & 0o7777)
        } else if (mode & S_IFMT) == S_IFDIR {
            mode
        } else {
            return Err(VmmError::invalid_input(
                "dir_mode",
                format!("directory '{normalized}' has non-directory mode 0o{mode:06o}"),
            ));
        };
        self.record_entry(&normalized, full_mode, 2, &[])?;
        Ok(self)
    }

    /// Append a regular file entry to the archive with POSIX mode `mode`.
    ///
    /// If `mode` omits file-type bits (`mode & 0o170000 == 0`), [`S_IFREG`] is
    /// automatically applied. Rejects empty, oversized, duplicate, or traversal
    /// paths, and payloads larger than `u32::MAX` or [`MAX_AGENT_BINARY_BYTES`].
    pub fn add_file(
        &mut self,
        path: &str,
        mode: u32,
        content: &[u8],
    ) -> Result<&mut Self, VmmError> {
        let normalized = normalize_cpio_path(path)?;
        if content.len() > MAX_AGENT_BINARY_BYTES {
            return Err(VmmError::invalid_input(
                "file_content",
                format!(
                    "entry '{normalized}' size {} exceeds maximum of {MAX_AGENT_BINARY_BYTES} bytes",
                    content.len()
                ),
            ));
        }
        let full_mode = if (mode & S_IFMT) == 0 {
            S_IFREG | (mode & 0o7777)
        } else if (mode & S_IFMT) == S_IFREG {
            mode
        } else {
            return Err(VmmError::invalid_input(
                "file_mode",
                format!("regular file '{normalized}' has non-regular mode 0o{mode:06o}"),
            ));
        };
        self.record_entry(&normalized, full_mode, 1, content)?;
        Ok(self)
    }

    fn record_entry(
        &mut self,
        normalized_path: &str,
        mode: u32,
        nlink: u32,
        content: &[u8],
    ) -> Result<(), VmmError> {
        if self.seen_paths.len() >= MAX_INITRAMFS_ENTRIES {
            return Err(VmmError::initramfs(
                "adding CPIO entry",
                format!("archive exceeds maximum of {MAX_INITRAMFS_ENTRIES} entries"),
            ));
        }
        if self.seen_paths.contains(normalized_path) {
            return Err(VmmError::invalid_input(
                "cpio_path",
                format!("duplicate archive entry '{normalized_path}'"),
            ));
        }

        // Enforce the archive-wide byte budget (including header, name, 4-byte
        // alignment, payload, TRAILER!!!, and optional 512-byte block padding)
        // BEFORE mutating `seen_paths`, `next_ino`, or `buf`.
        let entry_bytes =
            newc_record_len(normalized_path.len(), content.len()).ok_or_else(|| {
                VmmError::initramfs(
                    "adding CPIO entry",
                    format!("entry '{normalized_path}' length overflowed"),
                )
            })?;
        let projected_entries_len = self.buf.len().checked_add(entry_bytes).ok_or_else(|| {
            VmmError::initramfs("adding CPIO entry", "archive byte length overflowed")
        })?;
        let projected_final_len = finalized_archive_len(projected_entries_len, self.block_pad_512)
            .ok_or_else(|| {
                VmmError::initramfs(
                    "adding CPIO entry",
                    "finalized archive byte length overflowed",
                )
            })?;
        if projected_final_len > self.max_archive_bytes {
            return Err(VmmError::initramfs(
                "adding CPIO entry",
                format!(
                    "entry '{normalized_path}' would grow finalized archive to {projected_final_len} bytes, exceeding maximum of {} bytes",
                    self.max_archive_bytes
                ),
            ));
        }

        let next_ino = self.next_ino.checked_add(1).ok_or_else(|| {
            VmmError::initramfs("allocating inode", "CPIO inode counter overflowed")
        })?;
        let ino = self.next_ino;
        write_newc_record(&mut self.buf, ino, mode, nlink, normalized_path, content)?;
        self.seen_paths.insert(normalized_path.to_owned());
        self.next_ino = next_ino;
        Ok(())
    }

    /// Finalize the uncompressed SVR4 `newc` CPIO archive by appending
    /// `TRAILER!!!` (padded to a 4-byte boundary and optionally to a 512-byte
    /// CPIO block boundary).
    pub fn finish(mut self) -> Result<Vec<u8>, VmmError> {
        let final_len =
            finalized_archive_len(self.buf.len(), self.block_pad_512).ok_or_else(|| {
                VmmError::initramfs("finalizing CPIO archive", "archive byte length overflowed")
            })?;
        if final_len > self.max_archive_bytes {
            return Err(VmmError::initramfs(
                "finalizing CPIO archive",
                format!(
                    "finalized archive size {final_len} bytes exceeds maximum of {} bytes",
                    self.max_archive_bytes
                ),
            ));
        }

        write_newc_record(&mut self.buf, 0, 0, 1, CPIO_TRAILER_NAME, &[])?;
        if self.block_pad_512 {
            let rem = self.buf.len() % CPIO_BLOCK_SIZE;
            if rem != 0 {
                self.buf
                    .resize(self.buf.len() + (CPIO_BLOCK_SIZE - rem), 0u8);
            }
        }
        debug_assert_eq!(self.buf.len(), final_len);
        Ok(self.buf)
    }

    /// Finalize and compress the archive using deterministic gzip (`mtime = 0`,
    /// Unix OS byte `3`).
    pub fn finish_gzip(self) -> Result<Vec<u8>, VmmError> {
        let raw = self.finish()?;
        compress_gzip_deterministic(&raw)
    }

    /// Build, verify, and atomically publish a Hack microVM agent initramfs
    /// packaging `spec.agent_binary_path` as `/init` (`0o100755`), essential
    /// root directories (`dev`, `proc`, `sys`, `run`, `mnt`, `storage`, `etc`),
    /// and optional `/storage/.hack-local-owner` (`0o100600`).
    pub fn build_agent_initramfs(
        spec: &AgentInitramfsSpec,
        out_path: &Path,
    ) -> Result<InitramfsReport, VmmError> {
        validate_output_path(out_path)?;
        if spec.max_agent_bytes == 0 || spec.max_agent_bytes > MAX_AGENT_BINARY_BYTES {
            return Err(VmmError::invalid_input(
                "max_agent_bytes",
                format!("must be between 1 and {MAX_AGENT_BINARY_BYTES} bytes"),
            ));
        }

        let agent_bytes = read_bounded_agent_binary(&spec.agent_binary_path, spec.max_agent_bytes)?;
        let owner_bytes = match &spec.owner_token {
            Some(token) => Some(validate_owner_token(token)?),
            None => None,
        };

        let mut builder = Self::new().with_block_pad_512(spec.block_pad_512);
        for &(dir_name, dir_mode) in ESSENTIAL_ROOT_DIRS {
            builder.add_dir(dir_name, dir_mode)?;
        }
        builder.add_file("init", S_IFREG | 0o755, &agent_bytes)?;
        if let Some(ref token_payload) = owner_bytes {
            builder.add_file(INITRAMFS_OWNER_TOKEN_ENTRY, S_IFREG | 0o600, token_payload)?;
        }

        let raw_cpio = builder.finish()?;
        let raw_sha256_hex = sha256_hex(&raw_cpio);
        let final_bytes = if spec.gzip {
            compress_gzip_deterministic(&raw_cpio)?
        } else {
            raw_cpio.clone()
        };
        let sha256_hex = sha256_hex(&final_bytes);

        // Self-verify the generated artifact before publishing to disk.
        let entries = verify_newc_cpio(&final_bytes)?;

        let file_mode = if owner_bytes.is_some() { 0o600 } else { 0o644 };
        atomic_publish_file(out_path, &final_bytes, file_mode)?;

        Ok(InitramfsReport {
            output_path: out_path.to_path_buf(),
            gzip: spec.gzip,
            raw_bytes: raw_cpio.len(),
            written_bytes: final_bytes.len(),
            sha256_hex,
            raw_sha256_hex,
            entry_count: entries.len(),
            has_owner_token: owner_bytes.is_some(),
            entries,
        })
    }
}

/// Top-level helper calling [`InitramfsBuilder::build_agent_initramfs`].
pub fn build_agent_initramfs(
    spec: &AgentInitramfsSpec,
    out_path: &Path,
) -> Result<InitramfsReport, VmmError> {
    InitramfsBuilder::build_agent_initramfs(spec, out_path)
}

/// Verify an SVR4 `070701` `newc` CPIO archive (either raw `.cpio` or
/// gzip-compressed `.cpio.gz`).
///
/// Enforces:
/// - Bounded gzip decompression (rejecting streams exceeding
///   [`MAX_DECOMPRESSED_INITRAMFS_BYTES`])
/// - Exact `070701` magic and valid 8-digit ASCII hex fields for every entry
/// - Strict 4-byte NUL padding after both entry names and payloads
/// - No empty, traversal (`..`), or interior-NUL paths
/// - Presence of `TRAILER!!!` with zero-only trailing padding
/// - Presence of an executable, non-empty regular file at `/init` (`"init"`)
///
/// Returns the ordered list of verified non-trailer entries.
pub fn verify_newc_cpio(bytes: &[u8]) -> Result<Vec<CpioEntryInfo>, VmmError> {
    if bytes.is_empty() {
        return Err(VmmError::initramfs(
            "verifying CPIO archive",
            "archive is empty",
        ));
    }

    let decompressed_buf;
    let data: &[u8] = if bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b {
        decompressed_buf = decompress_gzip_bounded(bytes, MAX_DECOMPRESSED_INITRAMFS_BYTES)?;
        &decompressed_buf
    } else {
        if bytes.len() > MAX_DECOMPRESSED_INITRAMFS_BYTES {
            return Err(VmmError::initramfs(
                "verifying CPIO archive",
                format!(
                    "raw archive length {} exceeds maximum of {MAX_DECOMPRESSED_INITRAMFS_BYTES} bytes",
                    bytes.len()
                ),
            ));
        }
        bytes
    };

    let mut offset = 0usize;
    let mut entries = Vec::new();
    let mut found_trailer = false;
    let mut found_exec_init = false;

    while offset < data.len() {
        if !offset.is_multiple_of(4) {
            return Err(VmmError::initramfs(
                "verifying CPIO alignment",
                format!("entry header at offset {offset} is not 4-byte aligned"),
            ));
        }
        if data.len() - offset < NEWC_HEADER_LEN {
            return Err(VmmError::initramfs(
                "verifying CPIO header",
                format!(
                    "truncated header at offset {offset}: only {} bytes remaining",
                    data.len() - offset
                ),
            ));
        }
        let header = &data[offset..offset + NEWC_HEADER_LEN];
        if &header[0..6] != NEWC_MAGIC {
            return Err(VmmError::initramfs(
                "verifying CPIO magic",
                format!(
                    "invalid magic at offset {offset}: expected '070701', got {:?}",
                    String::from_utf8_lossy(&header[0..6])
                ),
            ));
        }

        let ino = parse_hex_u32(&header[6..14], "c_ino")?;
        let mode = parse_hex_u32(&header[14..22], "c_mode")?;
        let _uid = parse_hex_u32(&header[22..30], "c_uid")?;
        let _gid = parse_hex_u32(&header[30..38], "c_gid")?;
        let _nlink = parse_hex_u32(&header[38..46], "c_nlink")?;
        let _mtime = parse_hex_u32(&header[46..54], "c_mtime")?;
        let filesize = parse_hex_u32(&header[54..62], "c_filesize")?;
        let _devmajor = parse_hex_u32(&header[62..70], "c_devmajor")?;
        let _devminor = parse_hex_u32(&header[70..78], "c_devminor")?;
        let _rdevmajor = parse_hex_u32(&header[78..86], "c_rdevmajor")?;
        let _rdevminor = parse_hex_u32(&header[86..94], "c_rdevminor")?;
        let namesize = parse_hex_u32(&header[94..102], "c_namesize")?;
        let check = parse_hex_u32(&header[102..110], "c_check")?;
        if check != 0 {
            return Err(VmmError::initramfs(
                "verifying CPIO header",
                format!("non-zero c_check (0x{check:08x}) in newc (070701) entry"),
            ));
        }

        let namesize_usize = namesize as usize;
        if !(2..=MAX_CPIO_PATH_BYTES + 1).contains(&namesize_usize) {
            return Err(VmmError::initramfs(
                "verifying CPIO entry name",
                format!("invalid namesize {namesize_usize} at offset {offset}"),
            ));
        }

        let name_start = offset + NEWC_HEADER_LEN;
        let name_end = name_start.checked_add(namesize_usize).ok_or_else(|| {
            VmmError::initramfs("verifying CPIO entry name", "name offset overflow")
        })?;
        if name_end > data.len() {
            return Err(VmmError::initramfs(
                "verifying CPIO entry name",
                format!("truncated entry name at offset {offset}"),
            ));
        }
        let name_with_nul = &data[name_start..name_end];
        if name_with_nul.last() != Some(&0u8) {
            return Err(VmmError::initramfs(
                "verifying CPIO entry name",
                format!("entry name at offset {offset} is not NUL-terminated"),
            ));
        }
        let raw_name = &name_with_nul[..namesize_usize - 1];
        if raw_name.contains(&0u8) {
            return Err(VmmError::initramfs(
                "verifying CPIO entry name",
                format!("entry name at offset {offset} contains interior NUL"),
            ));
        }
        let name = std::str::from_utf8(raw_name).map_err(|_| {
            VmmError::initramfs(
                "verifying CPIO entry name",
                format!("entry name at offset {offset} is not valid UTF-8"),
            )
        })?;

        let name_pad = align4_padding(NEWC_HEADER_LEN + namesize_usize);
        let payload_start = name_end.checked_add(name_pad).ok_or_else(|| {
            VmmError::initramfs("verifying CPIO alignment", "padding offset overflow")
        })?;
        if payload_start > data.len() {
            return Err(VmmError::initramfs(
                "verifying CPIO alignment",
                format!("truncated 4-byte name padding after '{name}'"),
            ));
        }
        if data[name_end..payload_start].iter().any(|&b| b != 0) {
            return Err(VmmError::initramfs(
                "verifying CPIO alignment",
                format!("non-zero name alignment padding after '{name}'"),
            ));
        }

        let filesize_usize = filesize as usize;
        if filesize_usize > MAX_AGENT_BINARY_BYTES {
            return Err(VmmError::initramfs(
                "verifying CPIO payload",
                format!("entry '{name}' size {filesize_usize} exceeds limit"),
            ));
        }
        let payload_end = payload_start.checked_add(filesize_usize).ok_or_else(|| {
            VmmError::initramfs("verifying CPIO payload", "payload offset overflow")
        })?;
        if payload_end > data.len() {
            return Err(VmmError::initramfs(
                "verifying CPIO payload",
                format!("truncated payload for entry '{name}'"),
            ));
        }

        let payload_pad = align4_padding(filesize_usize);
        let next_offset = payload_end.checked_add(payload_pad).ok_or_else(|| {
            VmmError::initramfs("verifying CPIO alignment", "payload padding overflow")
        })?;
        if next_offset > data.len() {
            return Err(VmmError::initramfs(
                "verifying CPIO alignment",
                format!("truncated 4-byte payload padding after '{name}'"),
            ));
        }
        if data[payload_end..next_offset].iter().any(|&b| b != 0) {
            return Err(VmmError::initramfs(
                "verifying CPIO alignment",
                format!("non-zero payload alignment padding after '{name}'"),
            ));
        }

        if name == CPIO_TRAILER_NAME {
            if filesize != 0 {
                return Err(VmmError::initramfs(
                    "verifying CPIO trailer",
                    format!("TRAILER!!! entry must have size 0, got {filesize}"),
                ));
            }
            if data[next_offset..].iter().any(|&b| b != 0) {
                return Err(VmmError::initramfs(
                    "verifying CPIO trailer",
                    "unexpected non-zero trailing bytes after TRAILER!!!",
                ));
            }
            found_trailer = true;
            break;
        }

        let normalized = normalize_cpio_path(name)?;
        if entries.len() >= MAX_INITRAMFS_ENTRIES {
            return Err(VmmError::initramfs(
                "verifying CPIO archive",
                format!("archive exceeds maximum of {MAX_INITRAMFS_ENTRIES} entries"),
            ));
        }

        let is_dir = (mode & S_IFMT) == S_IFDIR;
        let is_file = (mode & S_IFMT) == S_IFREG;

        if normalized == "init" {
            if !is_file {
                return Err(VmmError::initramfs(
                    "verifying /init entry",
                    format!("/init must be a regular file, got mode 0o{mode:06o}"),
                ));
            }
            if (mode & 0o100) == 0 {
                return Err(VmmError::initramfs(
                    "verifying /init entry",
                    format!("/init must be executable, got mode 0o{mode:06o}"),
                ));
            }
            if filesize == 0 {
                return Err(VmmError::initramfs(
                    "verifying /init entry",
                    "/init binary must not be empty",
                ));
            }
            found_exec_init = true;
        }

        entries.push(CpioEntryInfo {
            path: normalized,
            mode,
            ino,
            size: filesize,
            is_dir,
            is_file,
        });
        offset = next_offset;
    }

    if !found_trailer {
        return Err(VmmError::initramfs(
            "verifying CPIO archive",
            "missing required TRAILER!!! record",
        ));
    }
    if !found_exec_init {
        return Err(VmmError::initramfs(
            "verifying CPIO archive",
            "missing required executable /init entry",
        ));
    }

    Ok(entries)
}

/// Compute the lowercase hex FIPS 180-4 SHA-256 digest of `data` with zero
/// external crates.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = sha256_bytes(data);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn align4_padding(len: usize) -> usize {
    (4 - (len % 4)) % 4
}

fn newc_record_len(name_len: usize, content_len: usize) -> Option<usize> {
    let namesize = name_len.checked_add(1)?;
    let header_and_name = NEWC_HEADER_LEN.checked_add(namesize)?;
    let name_padded = header_and_name.checked_add(align4_padding(header_and_name))?;
    let data_padded = content_len.checked_add(align4_padding(content_len))?;
    name_padded.checked_add(data_padded)
}

fn finalized_archive_len(raw_entries_len: usize, block_pad_512: bool) -> Option<usize> {
    let trailer_len = newc_record_len(CPIO_TRAILER_NAME.len(), 0)?;
    let with_trailer = raw_entries_len.checked_add(trailer_len)?;
    if block_pad_512 {
        let rem = with_trailer % CPIO_BLOCK_SIZE;
        if rem != 0 {
            with_trailer.checked_add(CPIO_BLOCK_SIZE - rem)
        } else {
            Some(with_trailer)
        }
    } else {
        Some(with_trailer)
    }
}

fn normalize_cpio_path(raw: &str) -> Result<String, VmmError> {
    if raw.contains('\0') {
        return Err(VmmError::InteriorNul { field: "cpio_path" });
    }
    if raw.contains('\\') {
        return Err(VmmError::invalid_input(
            "cpio_path",
            "backslashes are not permitted in initramfs paths",
        ));
    }
    let trimmed = raw.trim_start_matches('/');
    if trimmed.is_empty() {
        return Err(VmmError::invalid_input(
            "cpio_path",
            "entry path must not be empty",
        ));
    }
    if trimmed.len() > MAX_CPIO_PATH_BYTES {
        return Err(VmmError::invalid_input(
            "cpio_path",
            format!("entry path exceeds maximum of {MAX_CPIO_PATH_BYTES} bytes"),
        ));
    }
    if trimmed == CPIO_TRAILER_NAME {
        return Err(VmmError::invalid_input(
            "cpio_path",
            "TRAILER!!! is reserved for the CPIO terminator",
        ));
    }

    let mut clean_parts = Vec::new();
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(VmmError::invalid_input(
                "cpio_path",
                format!("invalid path component in '{raw}'"),
            ));
        }
        clean_parts.push(segment);
    }
    Ok(clean_parts.join("/"))
}

fn write_newc_record(
    out: &mut Vec<u8>,
    ino: u32,
    mode: u32,
    nlink: u32,
    name: &str,
    content: &[u8],
) -> Result<(), VmmError> {
    let namesize = u32::try_from(name.len().saturating_add(1))
        .map_err(|_| VmmError::invalid_input("cpio_path", "entry path length exceeds u32"))?;
    let filesize = u32::try_from(content.len())
        .map_err(|_| VmmError::invalid_input("file_content", "entry content exceeds u32"))?;

    let header = format!(
        "070701{ino:08X}{mode:08X}{uid:08X}{gid:08X}{nlink:08X}{mtime:08X}{filesize:08X}{devmaj:08X}{devmin:08X}{rdevmaj:08X}{rdevmin:08X}{namesize:08X}{check:08X}",
        uid = 0u32,
        gid = 0u32,
        mtime = 0u32,
        devmaj = 0u32,
        devmin = 0u32,
        rdevmaj = 0u32,
        rdevmin = 0u32,
        check = 0u32,
    );
    debug_assert_eq!(header.len(), NEWC_HEADER_LEN);

    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(name.as_bytes());
    out.push(0u8);

    let name_pad = align4_padding(NEWC_HEADER_LEN + name.len() + 1);
    out.resize(out.len() + name_pad, 0u8);

    out.extend_from_slice(content);
    let data_pad = align4_padding(content.len());
    out.resize(out.len() + data_pad, 0u8);

    Ok(())
}

fn parse_hex_u32(slice: &[u8], field: &'static str) -> Result<u32, VmmError> {
    let text = std::str::from_utf8(slice).map_err(|_| {
        VmmError::initramfs(
            "parsing CPIO header field",
            format!("header field '{field}' is not valid UTF-8"),
        )
    })?;
    u32::from_str_radix(text, 16).map_err(|_| {
        VmmError::initramfs(
            "parsing CPIO header field",
            format!("header field '{field}' has invalid hex '{text}'"),
        )
    })
}

fn compress_gzip_deterministic(raw: &[u8]) -> Result<Vec<u8>, VmmError> {
    let mut encoder = GzBuilder::new()
        .mtime(0)
        .operating_system(3)
        .write(Vec::new(), Compression::default());
    encoder.write_all(raw).map_err(|source| VmmError::Io {
        context: "gzip-compressing initramfs CPIO stream",
        source,
    })?;
    encoder.finish().map_err(|source| VmmError::Io {
        context: "finalizing gzip initramfs stream",
        source,
    })
}

fn decompress_gzip_bounded(bytes: &[u8], max_bytes: usize) -> Result<Vec<u8>, VmmError> {
    let decoder = GzDecoder::new(bytes);
    let mut limited = decoder.take((max_bytes as u64).saturating_add(1));
    let mut out = Vec::new();
    limited
        .read_to_end(&mut out)
        .map_err(|source| VmmError::Io {
            context: "decompressing gzip initramfs stream",
            source,
        })?;
    if out.len() > max_bytes {
        return Err(VmmError::initramfs(
            "decompressing gzip initramfs",
            format!("decompressed size exceeds maximum of {max_bytes} bytes"),
        ));
    }
    Ok(out)
}

fn read_bounded_agent_binary(path: &Path, max_bytes: usize) -> Result<Vec<u8>, VmmError> {
    let path_str = path.to_str().ok_or_else(|| {
        VmmError::invalid_input("agent_binary_path", "agent binary path must be valid UTF-8")
    })?;
    if path_str.trim().is_empty() {
        return Err(VmmError::invalid_input(
            "agent_binary_path",
            "agent binary path must not be empty",
        ));
    }
    let metadata = fs::metadata(path).map_err(|source| VmmError::Io {
        context: "statting hack-vm-agent binary",
        source,
    })?;
    if !metadata.is_file() {
        return Err(VmmError::invalid_input(
            "agent_binary_path",
            format!("'{}' is not a regular file", path.display()),
        ));
    }
    let file = File::open(path).map_err(|source| VmmError::Io {
        context: "opening hack-vm-agent binary",
        source,
    })?;
    let mut limited = file.take((max_bytes as u64).saturating_add(1));
    let mut bytes = Vec::new();
    limited
        .read_to_end(&mut bytes)
        .map_err(|source| VmmError::Io {
            context: "reading hack-vm-agent binary",
            source,
        })?;
    if bytes.is_empty() {
        return Err(VmmError::invalid_input(
            "agent_binary_path",
            "agent binary file must not be empty",
        ));
    }
    if bytes.len() > max_bytes {
        return Err(VmmError::invalid_input(
            "agent_binary_path",
            format!("agent binary exceeds maximum of {max_bytes} bytes"),
        ));
    }
    Ok(bytes)
}

fn validate_owner_token(token: &str) -> Result<Vec<u8>, VmmError> {
    if token.contains('\0') {
        return Err(VmmError::InteriorNul {
            field: "owner_token",
        });
    }
    if token.contains('\n') || token.contains('\r') {
        return Err(VmmError::invalid_input(
            "owner_token",
            "owner token must be a single line without newlines",
        ));
    }
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err(VmmError::invalid_input(
            "owner_token",
            "owner token must not be empty",
        ));
    }
    if trimmed.len() > MAX_OWNER_TOKEN_BYTES {
        return Err(VmmError::invalid_input(
            "owner_token",
            format!("owner token exceeds maximum of {MAX_OWNER_TOKEN_BYTES} bytes"),
        ));
    }
    let mut payload = trimmed.as_bytes().to_vec();
    payload.push(b'\n');
    Ok(payload)
}

fn validate_output_path(path: &Path) -> Result<(), VmmError> {
    let s = path
        .to_str()
        .ok_or_else(|| VmmError::invalid_input("out_path", "output path must be valid UTF-8"))?;
    if s.trim().is_empty() {
        return Err(VmmError::invalid_input(
            "out_path",
            "output path must not be empty",
        ));
    }
    if path.file_name().is_none() {
        return Err(VmmError::invalid_input(
            "out_path",
            "output path must include a file name",
        ));
    }
    Ok(())
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn atomic_publish_file(out_path: &Path, data: &[u8], mode: u32) -> Result<(), VmmError> {
    let parent = out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| VmmError::Io {
        context: "creating initramfs output parent directory",
        source,
    })?;

    let file_name = out_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("initramfs");
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    let mut guard = TempFileGuard::new(temp_path.clone());

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temp_path)
        .map_err(|source| VmmError::Io {
            context: "creating temporary initramfs file",
            source,
        })?;
    file.write_all(data).map_err(|source| VmmError::Io {
        context: "writing temporary initramfs file",
        source,
    })?;
    file.sync_all().map_err(|source| VmmError::Io {
        context: "syncing temporary initramfs file",
        source,
    })?;
    drop(file);

    fs::rename(&temp_path, out_path).map_err(|source| VmmError::Io {
        context: "atomically renaming initramfs into place",
        source,
    })?;
    guard.disarm();

    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Zero-dependency FIPS 180-4 SHA-256
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let full_blocks = data.chunks_exact(64);
    let rem = full_blocks.remainder();
    for block in full_blocks {
        sha256_compress(&mut state, block);
    }

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let total_tail_len = if rem.len() < 56 { 64 } else { 128 };
    tail[total_tail_len - 8..total_tail_len].copy_from_slice(&bit_len.to_be_bytes());
    for block in tail[..total_tail_len].chunks_exact(64) {
        sha256_compress(&mut state, block);
    }

    let mut out = [0u8; 32];
    for (i, word) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn sha256_compress(state: &mut [u32; 8], block: &[u8]) {
    let mut w = [0u32; 64];
    for (i, chunk) in block.chunks_exact(4).enumerate() {
        w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestTempDir {
        path: PathBuf,
    }

    impl TestTempDir {
        fn new(prefix: &str) -> Self {
            let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create initramfs test tempdir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn sha256_matches_nist_test_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn builds_and_verifies_deterministic_raw_and_gzip_agent_initramfs() {
        let dir = TestTempDir::new("hack-vmm-initramfs");
        let agent_path = dir.path().join("hack-vm-agent");
        // Fake static ELF payload.
        let mut fake_elf = b"\x7fELF\x02\x01\x01\x00".to_vec();
        fake_elf.extend_from_slice(b"hack-vm-agent-v2-fixture-payload");
        fs::write(&agent_path, &fake_elf).unwrap();

        // 1. Raw .cpio with owner token.
        let raw_out_a = dir.path().join("initramfs-a.cpio");
        let raw_out_b = dir.path().join("initramfs-b.cpio");
        let spec_raw = AgentInitramfsSpec::new(&agent_path)
            .with_owner_token("owner-token-123")
            .with_gzip(false);

        let report_a = build_agent_initramfs(&spec_raw, &raw_out_a).expect("build raw A");
        let report_b = build_agent_initramfs(&spec_raw, &raw_out_b).expect("build raw B");

        assert_eq!(report_a.sha256_hex, report_b.sha256_hex);
        assert_eq!(report_a.raw_sha256_hex, report_a.sha256_hex);
        assert_eq!(report_a.raw_bytes % CPIO_BLOCK_SIZE, 0);
        assert!(report_a.has_owner_token);
        assert_eq!(report_a.entry_count, ESSENTIAL_ROOT_DIRS.len() + 2);

        // Published file mode is strict 0o600 because owner_token is embedded.
        let mode = fs::metadata(&raw_out_a).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let raw_bytes = fs::read(&raw_out_a).unwrap();
        let verified = verify_newc_cpio(&raw_bytes).expect("verify raw cpio");
        assert_eq!(verified, report_a.entries);

        let init_entry = verified.iter().find(|e| e.path == "init").unwrap();
        assert_eq!(init_entry.mode, S_IFREG | 0o755);
        assert_eq!(init_entry.size as usize, fake_elf.len());
        assert!(init_entry.is_file);

        let owner_entry = verified
            .iter()
            .find(|e| e.path == INITRAMFS_OWNER_TOKEN_ENTRY)
            .unwrap();
        assert_eq!(owner_entry.mode, S_IFREG | 0o600);
        assert_eq!(owner_entry.size as usize, "owner-token-123\n".len());
        assert!(
            verified.iter().all(|e| e.path != "etc/hack-owner"),
            "legacy /etc/hack-owner path must not be emitted"
        );

        for &(expected_dir, expected_mode) in ESSENTIAL_ROOT_DIRS {
            let entry = verified
                .iter()
                .find(|e| e.path == expected_dir)
                .expect("essential dir must exist");
            assert!(entry.is_dir);
            assert_eq!(entry.mode, expected_mode);
        }

        // 2. Gzip-compressed .cpio.gz is also 100% deterministic across runs.
        let gz_out_a = dir.path().join("initramfs-a.cpio.gz");
        let gz_out_b = dir.path().join("initramfs-b.cpio.gz");
        let spec_gz = AgentInitramfsSpec::new(&agent_path).with_gzip(true);
        let gz_a = build_agent_initramfs(&spec_gz, &gz_out_a).expect("build gz A");
        let gz_b = build_agent_initramfs(&spec_gz, &gz_out_b).expect("build gz B");

        assert!(gz_a.gzip);
        assert!(!gz_a.has_owner_token);
        assert_eq!(gz_a.sha256_hex, gz_b.sha256_hex);
        assert_eq!(gz_a.raw_sha256_hex, gz_b.raw_sha256_hex);
        assert_eq!(gz_a.entry_count, ESSENTIAL_ROOT_DIRS.len() + 1);
        assert!(gz_a.written_bytes < gz_a.raw_bytes);

        let gz_bytes = fs::read(&gz_out_a).unwrap();
        assert_eq!(&gz_bytes[..2], &[0x1f, 0x8b]);
        let verified_gz = verify_newc_cpio(&gz_bytes).expect("verify gzip cpio");
        assert_eq!(verified_gz, gz_a.entries);
    }

    #[test]
    fn rejects_empty_oversized_traversal_duplicate_and_corrupt_archives() {
        let dir = TestTempDir::new("hack-vmm-initramfs-err");

        // Reject traversal, empty, NUL, backslash, duplicate paths in builder.
        let mut builder = InitramfsBuilder::new();
        assert!(builder.add_dir("", 0o755).is_err());
        assert!(builder.add_dir("../escape", 0o755).is_err());
        assert!(builder.add_dir("etc/../passwd", 0o755).is_err());
        assert!(builder.add_dir("etc/./foo", 0o755).is_err());
        assert!(builder.add_file("bad\\path", 0o644, b"x").is_err());
        assert!(builder.add_file("bad\0name", 0o644, b"x").is_err());
        assert!(builder.add_file("TRAILER!!!", 0o644, b"x").is_err());
        builder.add_dir("etc", 0o755).unwrap();
        assert!(builder.add_dir("/etc", 0o755).is_err());

        // Reject empty and oversized agent binary files.
        let empty_agent = dir.path().join("empty-agent");
        fs::write(&empty_agent, b"").unwrap();
        let err = build_agent_initramfs(
            &AgentInitramfsSpec::new(&empty_agent),
            &dir.path().join("out1.cpio"),
        )
        .expect_err("empty agent must fail");
        assert!(matches!(
            err,
            VmmError::InvalidInput {
                field: "agent_binary_path",
                ..
            }
        ));

        let big_agent = dir.path().join("big-agent");
        fs::write(&big_agent, vec![0x7f; 256]).unwrap();
        let err = build_agent_initramfs(
            &AgentInitramfsSpec::new(&big_agent).with_max_agent_bytes(128),
            &dir.path().join("out2.cpio"),
        )
        .expect_err("oversized agent must fail");
        assert!(matches!(
            err,
            VmmError::InvalidInput {
                field: "agent_binary_path",
                ..
            }
        ));

        // Reject newline/empty owner tokens.
        assert!(
            build_agent_initramfs(
                &AgentInitramfsSpec::new(&big_agent).with_owner_token("line1\nline2"),
                &dir.path().join("out3.cpio"),
            )
            .is_err()
        );

        // Verifier rejects empty bytes, bad magic, missing /init, non-exec /init, missing trailer.
        assert!(verify_newc_cpio(b"").is_err());
        assert!(verify_newc_cpio(b"070702badmagic").is_err());

        let mut no_init = InitramfsBuilder::new();
        no_init.add_dir("etc", 0o755).unwrap();
        let no_init_bytes = no_init.finish().unwrap();
        assert!(verify_newc_cpio(&no_init_bytes).is_err());

        let mut non_exec_init = InitramfsBuilder::new();
        non_exec_init.add_file("init", 0o644, b"#!/bin/sh").unwrap();
        let non_exec_bytes = non_exec_init.finish().unwrap();
        assert!(verify_newc_cpio(&non_exec_bytes).is_err());

        let mut valid = InitramfsBuilder::new().with_block_pad_512(false);
        valid.add_file("init", 0o755, b"ELF").unwrap();
        let mut truncated = valid.finish().unwrap();
        truncated.truncate(truncated.len() - 20);
        assert!(verify_newc_cpio(&truncated).is_err());
    }

    #[test]
    fn enforces_archive_wide_byte_limit_including_trailer_and_512_byte_padding() {
        // Invalid limits are rejected cleanly.
        assert!(InitramfsBuilder::new().with_max_archive_bytes(0).is_err());
        assert!(
            InitramfsBuilder::new()
                .with_max_archive_bytes(MAX_INITRAMFS_BYTES + 1)
                .is_err()
        );

        // Exact-boundary test with 512-byte block padding enabled:
        // "init" record: header(110) + "init\0"(5) + align4(1) = 116 bytes + payload_aligned.
        // "TRAILER!!!" record: header(110) + 11 + align4(3) = 124 bytes.
        // With payload = 272 bytes: 116 + 272 + 124 = 512 bytes exact!
        let mut exact = InitramfsBuilder::new()
            .with_block_pad_512(true)
            .with_max_archive_bytes(512)
            .unwrap();
        exact.add_file("init", 0o755, &[b'A'; 272]).unwrap();
        let bytes = exact.finish().unwrap();
        assert_eq!(bytes.len(), 512);
        verify_newc_cpio(&bytes).expect("exact 512-byte archive must verify");

        // Adding 1 more byte pushes raw+trailer to 516 -> 512-byte padding rounds
        // up to 1024 > 512, so add_file must fail BEFORE mutating the builder.
        let mut padded_over = InitramfsBuilder::new()
            .with_block_pad_512(true)
            .with_max_archive_bytes(512)
            .unwrap();
        padded_over.add_file("init", 0o755, b"ELF").unwrap();
        let err = padded_over
            .add_file("second", 0o644, &[b'B'; 260])
            .expect_err("512-byte block padding overflow must be rejected before append");
        assert!(matches!(
            err,
            VmmError::Initramfs {
                context: "adding CPIO entry",
                ..
            }
        ));
        // Because rejection occurred prior to mutating state, the builder still
        // produces a valid archive containing only `/init` and accepts a smaller
        // file under the same name `"second"`.
        padded_over.add_file("second", 0o644, b"ok").unwrap();
        let finalized = padded_over.finish().unwrap();
        assert_eq!(finalized.len(), 512);
        let entries = verify_newc_cpio(&finalized).expect("recovered archive verifies");
        assert_eq!(entries.len(), 2);

        // Default 256 MiB archive-wide limit rejects multiple <128 MiB files
        // whose combined archive size would exceed MAX_INITRAMFS_BYTES.
        let chunk = vec![0x55u8; 90 * 1024 * 1024];
        let mut large = InitramfsBuilder::new();
        large.add_file("init", 0o755, &chunk).unwrap();
        large.add_file("blob1", 0o644, &chunk).unwrap();
        let err = large
            .add_file("blob2", 0o644, &chunk)
            .expect_err("3x90 MiB must exceed default 256 MiB archive limit");
        assert!(matches!(
            err,
            VmmError::Initramfs {
                context: "adding CPIO entry",
                ..
            }
        ));
        // Builder remains consistent and finishes cleanly within the 256 MiB cap.
        let archive = large.finish().unwrap();
        assert!(archive.len() <= MAX_INITRAMFS_BYTES);
    }
}
