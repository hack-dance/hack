//! The release archive is pinned, verified before extraction, and never installed globally.
pub(super) mod retained_vmm;
use super::{
    process::{clean_command, run},
    state::{self, io},
};
use crate::{Candidate, CandidateError, reject_aliased_state};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub version: String,
    pub archive_sha256: String,
    pub tree_sha256: String,
}

pub fn digest(path: &Path) -> Result<String, CandidateError> {
    digest_file(File::open(path).map_err(io)?)
}

fn digest_file(file: File) -> Result<String, CandidateError> {
    const MAX_BYTES: u64 = 128 * 1024 * 1024;
    if file.metadata().map_err(io)?.len() > MAX_BYTES {
        return Err(CandidateError::new(
            "artifact_invalid",
            "Artifact file exceeds the pinned package's 128 MiB per-file limit.",
        ));
    }
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    let mut file = file.take(MAX_BYTES + 1);
    loop {
        let n = file.read(&mut buffer).map_err(io)?;
        if file.limit() == 0 {
            return Err(CandidateError::new(
                "artifact_invalid",
                "Artifact grew beyond its size limit.",
            ));
        }
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(format!("{:x}", crate::Hex(hash.finalize())))
}

fn tree_digest(root: &Path) -> Result<String, CandidateError> {
    rootfs_digest(root, None)
}

pub fn rootfs_digest(root: &Path, marker: Option<&str>) -> Result<String, CandidateError> {
    fn visit(
        base: &Path,
        path: &Path,
        hash: &mut Sha256,
        marker: Option<&str>,
    ) -> Result<(), CandidateError> {
        let mut entries = fs::read_dir(path)
            .map_err(io)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(io)?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let relative = path.strip_prefix(base).expect("tree child");
            let text = relative.to_str().ok_or_else(|| {
                CandidateError::new("artifact_invalid", "Non-UTF8 artifact path.")
            })?;
            if marker == Some(text) {
                let m = fs::symlink_metadata(&path).map_err(io)?;
                if !m.is_file()
                    || m.nlink() != 1
                    || m.len() > 1024
                    || m.uid() != unsafe { libc::geteuid() }
                {
                    return Err(CandidateError::new(
                        "artifact_invalid",
                        "Unsafe readiness marker.",
                    ));
                }
                continue;
            }
            hash.update((text.len() as u64).to_le_bytes());
            hash.update(text.as_bytes());
            let m = fs::symlink_metadata(&path).map_err(io)?;
            hash.update(m.mode().to_le_bytes());
            if m.is_dir() {
                hash.update(b"directory");
                visit(base, &path, hash, marker)?;
            } else if m.is_file() {
                hash.update(b"file");
                hash.update(digest(&path)?);
            } else if m.file_type().is_symlink() {
                hash.update(b"symlink");
                let target = fs::read_link(&path).map_err(io)?;
                hash.update(target.as_os_str().as_encoded_bytes());
                // Guest rootfs links may be absolute guest paths; never follow them on host.
            } else {
                return Err(CandidateError::new(
                    "artifact_invalid",
                    "Unexpected special artifact file.",
                ));
            }
        }
        Ok(())
    }
    let mut hash = Sha256::new();
    visit(root, root, &mut hash, marker)?;
    Ok(format!("{:x}", crate::Hex(hash.finalize())))
}

pub const VMM_PROVIDER_VERSION: &str = "0.1.0";

/// Retained provider directory written by pre-Phase-3 (`v5.0.0-next.36`) installs.
/// Read-only fallback so upgrading a `next.36` home can stop a running legacy
/// `smolvm-bin` pool and reuse its pinned `libkrun`, `agent-rootfs`, and disk
/// templates without forcing a destructive reset.
pub const LEGACY_SMOLVM_DIR: &str = "smolvm-1.35.4-darwin-arm64";

/// Pinned SHA-256 of the `smolvm-bin` executable inside `providers/smolvm-1.35.4-darwin-arm64/`
/// (identical across `smolvm` 1.35.4 and `provider-smolvm-1.35.4-hack.1`).
pub const LEGACY_SMOLVM_BIN_SHA256: &str =
    "d34262fb6db33ac14819a3ea25beeb12848c71554ef8e4c4227781ac64c7b983";

/// Compressed disk template digests shipped by `v5.0.0-next.36` (`provider-smolvm-1.35.4-hack.1`).
const LEGACY_SMOLVM_TEMPLATES: [(&str, &str); 2] = [
    (
        "storage-template.ext4.zst",
        "2444c7d310c21de3dcee067d47c2fbc03bae992f3bb988e0d2a5e2fb3e21fe69",
    ),
    (
        "overlay-template.ext4.zst",
        "25d60ee209b22bf371f5e53c132c0cd92ad050e06a74b905ff03fefe76d9a5e0",
    ),
];

/// Directory holding the prepared `hack-vmm` provider tree (`lib/`, `bin/`, `agent-rootfs/`).
pub fn vmm_root(candidate: &Candidate) -> PathBuf {
    candidate.state_root.join("providers/hack-vmm")
}

/// Directory holding a retained pre-Phase-3 (`next.36`) SmolVM provider tree, if present.
pub fn legacy_smolvm_root(candidate: &Candidate) -> PathBuf {
    candidate
        .state_root
        .join("providers")
        .join(LEGACY_SMOLVM_DIR)
}

/// Resolve the guest `agent-rootfs` directory from the prepared `hack-vmm` provider tree,
/// staged beside the resolved `hack-vmm` binary, or retained from a pre-Phase-3 (`next.36`)
/// home. Refuses symlinks or non-directories.
pub fn resolve_agent_rootfs(candidate: &Candidate) -> Result<PathBuf, CandidateError> {
    let mut candidates = vec![vmm_root(candidate).join("agent-rootfs")];
    if let Ok(backend) = super::vm_backend::HackVmmBackend::resolve(candidate)
        && let Some(bin_dir) = backend.binary().parent()
    {
        candidates.push(bin_dir.join("agent-rootfs"));
        if let Some(parent) = bin_dir.parent() {
            candidates.push(parent.join("agent-rootfs"));
        }
    }
    candidates.push(legacy_smolvm_root(candidate).join("agent-rootfs"));
    for path in candidates {
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => return Ok(path),
            Ok(_) => {
                return Err(CandidateError::new(
                    "artifact_invalid",
                    format!(
                        "Guest agent-rootfs at {} must be a regular non-symlink directory.",
                        path.display()
                    ),
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(io(error)),
        }
    }
    Err(CandidateError::new(
        "hack_vmm_agent_rootfs_missing",
        "Guest agent-rootfs was not found in providers/hack-vmm/agent-rootfs, beside hack-vmm, or in a retained legacy provider tree; refusing incomplete setup or boot.",
    ))
}

const AGENT_ROOTFS_ARCHIVE_NAME: &str = "agent-rootfs.tar.gz";
const AGENT_ROOTFS_STAMP_NAME: &str = "agent-rootfs.sha256";
const MAX_AGENT_ROOTFS_ENTRIES: usize = 16_384;
const MAX_AGENT_ROOTFS_BYTES: u64 = 256 * 1024 * 1024;

/// Pinned SHA-256 of the deterministic `agent-rootfs.tar.gz` archive built by
/// `scripts/prepare-vmm-provider-archive.ts` and `scripts/stage-vmm-libraries.ts`
/// from the reviewed `provider-smolvm-1.35.4-hack.1` base archive.
pub const PINNED_AGENT_ROOTFS_ARCHIVE_SHA256: &str =
    "aa3694c431f786699ab13721276d8755da2624fd968620a79e604cc42b9f70c9";

fn verify_agent_rootfs_archive_digest(
    archive: &Path,
    expected_sha256: &str,
) -> Result<String, CandidateError> {
    let actual = digest(archive)?;
    if actual != expected_sha256 {
        return Err(CandidateError::new(
            "artifact_digest_mismatch",
            format!(
                "Guest agent-rootfs archive at {} failed SHA-256 verification (expected {expected_sha256}, got {actual}).",
                archive.display()
            ),
        ));
    }
    Ok(actual)
}

/// Resolve a flat compressed `agent-rootfs.tar.gz` archive staged in `providers/hack-vmm/`
/// or beside the resolved `hack-vmm` binary (or its parent `assets/` directory). Refuses
/// symlinks or non-regular files.
pub fn resolve_agent_rootfs_archive(
    candidate: &Candidate,
) -> Result<Option<PathBuf>, CandidateError> {
    let mut candidates = vec![vmm_root(candidate).join(AGENT_ROOTFS_ARCHIVE_NAME)];
    if let Ok(backend) = super::vm_backend::HackVmmBackend::resolve(candidate)
        && let Some(bin_dir) = backend.binary().parent()
    {
        candidates.push(bin_dir.join(AGENT_ROOTFS_ARCHIVE_NAME));
        if let Some(parent) = bin_dir.parent() {
            candidates.push(parent.join(AGENT_ROOTFS_ARCHIVE_NAME));
        }
    }
    for path in candidates {
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.file_type().is_symlink() && meta.is_file() => return Ok(Some(path)),
            Ok(_) => {
                return Err(CandidateError::new(
                    "artifact_invalid",
                    format!(
                        "Guest agent-rootfs archive at {} must be a regular non-symlink file.",
                        path.display()
                    ),
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(io(error)),
        }
    }
    Ok(None)
}

/// Read-only check that guest `agent-rootfs` is available either as a staged
/// `agent-rootfs.tar.gz` archive matching [`PINNED_AGENT_ROOTFS_ARCHIVE_SHA256`]
/// or as an unpacked `agent-rootfs/` directory. Never writes to disk.
pub fn verify_agent_rootfs_available(candidate: &Candidate) -> Result<(), CandidateError> {
    verify_agent_rootfs_available_with_expected_sha(candidate, PINNED_AGENT_ROOTFS_ARCHIVE_SHA256)
}

fn verify_agent_rootfs_available_with_expected_sha(
    candidate: &Candidate,
    expected_sha256: &str,
) -> Result<(), CandidateError> {
    if let Some(archive) = resolve_agent_rootfs_archive(candidate)? {
        verify_agent_rootfs_archive_digest(&archive, expected_sha256)?;
        return Ok(());
    }
    resolve_agent_rootfs(candidate).map(|_| ())
}

fn set_dir_permissions_no_follow(dir: &Path, mode: u32) -> Result<(), CandidateError> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)
        .map_err(|error| {
            if error.raw_os_error() == Some(libc::ELOOP)
                || error.raw_os_error() == Some(libc::ENOTDIR)
            {
                CandidateError::new(
                    "artifact_invalid",
                    format!(
                        "Expected a real non-symlink directory while extracting guest agent-rootfs at {}.",
                        dir.display()
                    ),
                )
            } else {
                io(error)
            }
        })?;
    file.set_permissions(fs::Permissions::from_mode(mode))
        .map_err(io)
}

fn make_dirs_writable_no_follow(dir: &Path) {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return;
    }
    let _ = set_dir_permissions_no_follow(dir, meta.mode() | 0o700);
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Ok(child_meta) = fs::symlink_metadata(&path)
            && !child_meta.file_type().is_symlink()
            && child_meta.is_dir()
        {
            make_dirs_writable_no_follow(&path);
        }
    }
}

fn remove_tree_no_follow(dir: &Path) {
    make_dirs_writable_no_follow(dir);
    let _ = fs::remove_dir_all(dir);
}

fn extract_agent_rootfs_archive(
    archive_path: &Path,
    staging_root: &Path,
) -> Result<(), CandidateError> {
    let file = File::open(archive_path).map_err(io)?;
    let decoder = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    let mut root_mode: u32 = 0o755;
    let mut dirs_to_restore: std::collections::BTreeMap<PathBuf, u32> =
        std::collections::BTreeMap::new();
    let mut entry_count: usize = 0;
    let mut total_bytes: u64 = 0;

    let entries = archive.entries().map_err(|error| {
        CandidateError::new(
            "artifact_invalid",
            format!("Unable to read guest agent-rootfs archive: {error}"),
        )
    })?;

    for entry_res in entries {
        entry_count += 1;
        if entry_count > MAX_AGENT_ROOTFS_ENTRIES {
            return Err(CandidateError::new(
                "artifact_invalid",
                "Guest agent-rootfs archive exceeds entry limit.",
            ));
        }
        let mut entry = entry_res.map_err(|error| {
            CandidateError::new(
                "artifact_invalid",
                format!("Invalid guest agent-rootfs archive entry: {error}"),
            )
        })?;
        let raw_path = entry
            .path()
            .map_err(|error| {
                CandidateError::new(
                    "artifact_invalid",
                    format!("Invalid guest agent-rootfs entry path: {error}"),
                )
            })?
            .into_owned();
        let entry_type = entry.header().entry_type();
        let mode = entry.header().mode().map_err(io)? & 0o7777;

        let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
        for component in raw_path.components() {
            match component {
                std::path::Component::Normal(part) => parts.push(part),
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_) => {
                    return Err(CandidateError::new(
                        "artifact_invalid",
                        format!(
                            "Unsafe path in guest agent-rootfs archive: {}",
                            raw_path.display()
                        ),
                    ));
                }
            }
        }
        if parts.first().and_then(|part| part.to_str()) == Some("agent-rootfs") {
            parts.remove(0);
        }
        if parts.is_empty() {
            if entry_type == tar::EntryType::Directory {
                root_mode = mode;
                continue;
            }
            return Err(CandidateError::new(
                "artifact_invalid",
                "Guest agent-rootfs archive contains non-directory root entry.",
            ));
        }

        let mut dest = staging_root.to_path_buf();
        let mut existing_dir = false;
        for (idx, part) in parts.iter().enumerate() {
            dest.push(part);
            let is_last = idx + 1 == parts.len();
            match fs::symlink_metadata(&dest) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(CandidateError::new(
                            "artifact_invalid",
                            format!(
                                "Unsafe symlink path in guest agent-rootfs archive: {}",
                                raw_path.display()
                            ),
                        ));
                    }
                    if !is_last {
                        if !meta.is_dir() {
                            return Err(CandidateError::new(
                                "artifact_invalid",
                                format!(
                                    "Non-directory ancestor in guest agent-rootfs archive: {}",
                                    raw_path.display()
                                ),
                            ));
                        }
                    } else if entry_type == tar::EntryType::Directory {
                        if !meta.is_dir() {
                            return Err(CandidateError::new(
                                "artifact_invalid",
                                format!(
                                    "Directory entry collides with non-directory in guest agent-rootfs archive: {}",
                                    raw_path.display()
                                ),
                            ));
                        }
                        existing_dir = true;
                    } else {
                        return Err(CandidateError::new(
                            "artifact_invalid",
                            format!(
                                "Duplicate entry path in guest agent-rootfs archive: {}",
                                raw_path.display()
                            ),
                        ));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if !is_last {
                        fs::DirBuilder::new()
                            .mode(0o700)
                            .create(&dest)
                            .map_err(io)?;
                    }
                }
                Err(error) => return Err(io(error)),
            }
        }

        match entry_type {
            tar::EntryType::Directory => {
                if !existing_dir {
                    fs::DirBuilder::new()
                        .mode(mode | 0o700)
                        .create(&dest)
                        .map_err(io)?;
                }
                set_dir_permissions_no_follow(&dest, mode | 0o700)?;
                dirs_to_restore.insert(dest, mode);
            }
            tar::EntryType::Regular => {
                let size = entry.header().size().map_err(io)?;
                total_bytes = total_bytes.saturating_add(size);
                if total_bytes > MAX_AGENT_ROOTFS_BYTES {
                    return Err(CandidateError::new(
                        "artifact_invalid",
                        "Guest agent-rootfs archive exceeds extracted size limit.",
                    ));
                }
                let mut out = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .mode(mode)
                    .open(&dest)
                    .map_err(io)?;
                std::io::copy(&mut entry, &mut out).map_err(io)?;
                out.set_permissions(fs::Permissions::from_mode(mode))
                    .map_err(io)?;
            }
            tar::EntryType::Symlink => {
                let target = entry
                    .link_name()
                    .map_err(io)?
                    .ok_or_else(|| {
                        CandidateError::new(
                            "artifact_invalid",
                            format!(
                                "Symlink entry without target in guest agent-rootfs archive: {}",
                                raw_path.display()
                            ),
                        )
                    })?
                    .into_owned();
                std::os::unix::fs::symlink(&target, &dest).map_err(io)?;
            }
            other => {
                return Err(CandidateError::new(
                    "artifact_invalid",
                    format!(
                        "Unsupported entry type ({other:?}) in guest agent-rootfs archive: {}",
                        raw_path.display()
                    ),
                ));
            }
        }
    }

    let mut dirs_deepest_first: Vec<(PathBuf, u32)> = dirs_to_restore.into_iter().collect();
    dirs_deepest_first.sort_by_key(|b| std::cmp::Reverse(b.0.components().count()));
    for (dir, mode) in dirs_deepest_first {
        set_dir_permissions_no_follow(&dir, mode)?;
    }
    set_dir_permissions_no_follow(staging_root, root_mode)?;
    Ok(())
}

/// Ensure an unpacked `agent-rootfs` directory is ready for `prepare_rootfs` or setup.
///
/// When a flat `agent-rootfs.tar.gz` archive is staged beside `hack-vmm` (as shipped in
/// release and prerelease bundles), verify it against [`PINNED_AGENT_ROOTFS_ARCHIVE_SHA256`]
/// and atomically extract it into `providers/hack-vmm/agent-rootfs` whenever absent or
/// whenever the recorded archive SHA-256 changes. Otherwise fall back to an already-unpacked
/// `agent-rootfs/` directory via [`resolve_agent_rootfs`].
pub fn ensure_agent_rootfs(candidate: &Candidate) -> Result<PathBuf, CandidateError> {
    ensure_agent_rootfs_with_expected_sha(candidate, PINNED_AGENT_ROOTFS_ARCHIVE_SHA256)
}

fn ensure_agent_rootfs_with_expected_sha(
    candidate: &Candidate,
    expected_sha256: &str,
) -> Result<PathBuf, CandidateError> {
    let Some(archive) = resolve_agent_rootfs_archive(candidate)? else {
        return resolve_agent_rootfs(candidate);
    };
    let archive_sha = verify_agent_rootfs_archive_digest(&archive, expected_sha256)?;
    let root = vmm_root(candidate);
    let target = root.join("agent-rootfs");
    let stamp = root.join(AGENT_ROOTFS_STAMP_NAME);

    if let Ok(recorded) = fs::read_to_string(&stamp)
        && recorded.trim() == archive_sha
        && let Ok(meta) = fs::symlink_metadata(&target)
        && !meta.file_type().is_symlink()
        && meta.is_dir()
    {
        return Ok(target);
    }

    state::private_directory(&candidate.state_root.join("providers"))?;
    state::private_directory(&root)?;
    reject_aliased_state(&root)?;

    static STAGE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = STAGE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id();
    let staging = root.join(format!(".agent-rootfs-stage-{pid}-{seq}"));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&staging)
        .map_err(io)?;
    if let Err(error) = extract_agent_rootfs_archive(&archive, &staging) {
        remove_tree_no_follow(&staging);
        return Err(error);
    }

    let previous = root.join(format!(".agent-rootfs-old-{pid}-{seq}"));
    let had_previous = match fs::symlink_metadata(&target) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => {
            fs::rename(&target, &previous).map_err(|error| {
                remove_tree_no_follow(&staging);
                io(error)
            })?;
            true
        }
        Ok(_) => {
            remove_tree_no_follow(&staging);
            return Err(CandidateError::new(
                "artifact_invalid",
                format!(
                    "Guest agent-rootfs at {} must be a regular non-symlink directory.",
                    target.display()
                ),
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            remove_tree_no_follow(&staging);
            return Err(io(error));
        }
    };

    if let Err(error) = fs::rename(&staging, &target) {
        if had_previous {
            let _ = fs::rename(&previous, &target);
        }
        remove_tree_no_follow(&staging);
        return Err(io(error));
    }
    if had_previous {
        remove_tree_no_follow(&previous);
    }

    let stamp_tmp = root.join(format!(".agent-rootfs-sha256-{pid}-{seq}"));
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&stamp_tmp)
        .and_then(|mut file| {
            use std::io::Write as _;
            writeln!(file, "{archive_sha}")?;
            file.sync_all()
        })
        .map_err(io)?;
    fs::rename(&stamp_tmp, &stamp).map_err(|error| {
        let _ = fs::remove_file(&stamp_tmp);
        io(error)
    })?;
    Ok(target)
}

/// Resolve a compressed guest disk template (`storage-template.ext4.zst` or
/// `overlay-template.ext4.zst`) from `providers/hack-vmm/`, staged beside the resolved
/// `hack-vmm` binary, or retained from a pre-Phase-3 (`next.36`) home. Refuses symlinks
/// or non-regular files.
pub fn resolve_guest_template(
    candidate: &Candidate,
    name: &str,
) -> Result<Option<PathBuf>, CandidateError> {
    let mut candidates = vec![vmm_root(candidate).join(name)];
    if let Ok(backend) = super::vm_backend::HackVmmBackend::resolve(candidate)
        && let Some(bin_dir) = backend.binary().parent()
    {
        candidates.push(bin_dir.join(name));
        if let Some(parent) = bin_dir.parent() {
            candidates.push(parent.join(name));
        }
    }
    candidates.push(legacy_smolvm_root(candidate).join(name));
    for path in candidates {
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.file_type().is_symlink() && meta.is_file() => return Ok(Some(path)),
            Ok(_) => {
                return Err(CandidateError::new(
                    "artifact_invalid",
                    format!(
                        "Guest disk template at {} must be a regular non-symlink file.",
                        path.display()
                    ),
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(io(error)),
        }
    }
    Ok(None)
}

/// Returns `true` when `digest_hex` matches a verified pre-Phase-3 (`next.36`) compressed
/// disk template (either the pinned `next.36` release template digest or the retained
/// `providers/smolvm-1.35.4-darwin-arm64/<name>` regular file). Used so upgrading a `next.36`
/// home never fails with `artifact_digest_mismatch` when a newer provider ships rebuilt
/// templates, while tampered templates are still rejected.
pub(super) fn matches_legacy_guest_template(
    candidate: &Candidate,
    name: &str,
    digest_hex: &str,
) -> Result<bool, CandidateError> {
    if LEGACY_SMOLVM_TEMPLATES
        .iter()
        .any(|(template, pinned)| *template == name && *pinned == digest_hex)
    {
        return Ok(true);
    }
    let legacy = legacy_smolvm_root(candidate).join(name);
    match fs::symlink_metadata(&legacy) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_file() => {
            Ok(digest(&legacy)? == digest_hex)
        }
        Ok(_) => Err(CandidateError::new(
            "artifact_invalid",
            format!(
                "Legacy guest disk template at {} must be a regular non-symlink file.",
                legacy.display()
            ),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io(error)),
    }
}

/// If `owner` records a running pre-Phase-3 (`next.36`) `smolvm-bin` executable at the
/// exact pinned legacy path `providers/smolvm-1.35.4-darwin-arm64/smolvm-bin`, return it.
pub(super) fn legacy_smolvm_owner_binary(
    candidate: &Candidate,
    owner: &state::Owner,
) -> Option<PathBuf> {
    let expected = legacy_smolvm_root(candidate).join("smolvm-bin");
    let proc_id = owner.process.as_ref()?;
    if proc_id.executable == expected
        && !proc_id
            .executable
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Some(expected);
    }
    None
}
/// Verify the `hack-vmm` backend is resolved and passes preflight.
pub fn verify_vmm(candidate: &Candidate) -> Result<Artifact, CandidateError> {
    verify_hack_vmm(candidate)
}

fn verify_hack_vmm(candidate: &Candidate) -> Result<Artifact, CandidateError> {
    use super::vm_backend::VmBackend as _;
    let backend = super::vm_backend::HackVmmBackend::resolve(candidate)?;
    let report = backend.preflight()?;
    if !report.ready {
        return Err(CandidateError::new(
            "hack_vmm_preflight_failed",
            report
                .detail
                .unwrap_or_else(|| "hack-vmm preflight reported backend is not ready.".to_owned()),
        ));
    }
    Ok(Artifact {
        version: "hack-vmm".to_owned(),
        archive_sha256: String::new(),
        tree_sha256: String::new(),
    })
}

/// Verify the provider backend before stopping a pool that is already running.
///
/// When stopping a pre-upgrade `next.36` pool whose recorded process is the pinned legacy
/// `providers/smolvm-1.35.4-darwin-arm64/smolvm-bin`, verify that exact executable's
/// ownership, permissions, and SHA-256 directly instead of requiring `hack-vmm` preflight
/// (so `runtime down` can cleanly stop an already-running legacy pool during upgrade).
pub(super) fn verify_for_stop(
    candidate: &Candidate,
    owner: &state::Owner,
) -> Result<Artifact, CandidateError> {
    verify_for_stop_with_legacy_digest(candidate, owner, LEGACY_SMOLVM_BIN_SHA256)
}

fn verify_for_stop_with_legacy_digest(
    candidate: &Candidate,
    owner: &state::Owner,
    expected_legacy_sha256: &str,
) -> Result<Artifact, CandidateError> {
    if let Some(legacy_bin) = legacy_smolvm_owner_binary(candidate, owner) {
        let Some(parent) = legacy_bin.parent() else {
            return Err(CandidateError::new(
                "artifact_invalid",
                "Legacy SmolVM binary path has no parent directory.",
            ));
        };
        reject_aliased_state(parent)?;
        let meta = fs::symlink_metadata(&legacy_bin).map_err(io)?;
        if meta.file_type().is_symlink()
            || !meta.is_file()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.permissions().mode() & 0o111 == 0
        {
            return Err(CandidateError::new(
                "artifact_invalid",
                format!(
                    "Legacy SmolVM binary at {} must be an owned regular executable.",
                    legacy_bin.display()
                ),
            ));
        }
        if digest(&legacy_bin)? != expected_legacy_sha256 {
            return Err(CandidateError::new(
                "artifact_digest_mismatch",
                format!(
                    "Legacy SmolVM binary at {} does not match the pinned 1.35.4 digest.",
                    legacy_bin.display()
                ),
            ));
        }
        return Ok(Artifact {
            version: LEGACY_SMOLVM_DIR.to_owned(),
            archive_sha256: String::new(),
            tree_sha256: String::new(),
        });
    }
    verify_hack_vmm(candidate)
}

/// Verify a prepared tree against its record before anything executes from it.
pub(super) fn verify_tree(
    candidate: &Candidate,
    pin: &TreePin,
) -> Result<Artifact, CandidateError> {
    let providers = candidate.state_root.join("providers");
    let prepared = providers.join(pin.directory);
    reject_aliased_state(&prepared)?;
    let artifact: Artifact = state::read(&providers.join(pin.record))?;
    if artifact.version != pin.version || artifact.archive_sha256 != pin.archive_sha256 {
        return Err(pin_changed(pin, &artifact));
    }
    if artifact.tree_sha256 != tree_digest(&prepared)? {
        return Err(CandidateError::new("artifact_digest_mismatch", pin.changed));
    }
    Ok(artifact)
}

/// The cheap part of [`verify_tree`]: the preparation record names this executor's pin and
/// the prepared tree is not an alias. Hashes nothing; returns the record, whose
/// `tree_sha256` is the tree's content anchor.
pub(super) fn verify_record(
    candidate: &Candidate,
    pin: &TreePin,
) -> Result<Artifact, CandidateError> {
    let providers = candidate.state_root.join("providers");
    reject_aliased_state(&providers.join(pin.directory))?;
    let artifact: Artifact = state::read(&providers.join(pin.record))?;
    if artifact.version != pin.version || artifact.archive_sha256 != pin.archive_sha256 {
        return Err(pin_changed(pin, &artifact));
    }
    Ok(artifact)
}

/// Where a prepared tree lives in this home.
pub(super) fn tree_root(candidate: &Candidate, pin: &TreePin) -> std::path::PathBuf {
    candidate.state_root.join("providers").join(pin.directory)
}

/// The metadata digest ([`super::tree_witness::metadata_digest`]) of a prepared tree.
pub(super) fn tree_metadata(
    candidate: &Candidate,
    pin: &TreePin,
) -> Result<String, CandidateError> {
    super::tree_witness::metadata_digest(&tree_root(candidate, pin), None)
}

/// [`verify_tree`]'s content proof, bracketed by the tree's metadata digest. Returns what the
/// proof witnessed; a tree whose metadata changed while it was hashed is refused, so the
/// witness never names metadata the content proof did not cover.
pub(super) fn verify_witnessed(
    candidate: &Candidate,
    pin: &TreePin,
) -> Result<super::tree_witness::Proven, CandidateError> {
    let before = tree_metadata(candidate, pin)?;
    super::tree_witness::note_content_proof();
    let artifact = verify_tree(candidate, pin)?;
    if tree_metadata(candidate, pin)? != before {
        return Err(CandidateError::new("artifact_digest_mismatch", pin.changed));
    }
    Ok(super::tree_witness::Proven {
        metadata: before,
        content: artifact.tree_sha256,
    })
}

/// The refusal for a home prepared under another provider pin. A pin bump is not an
/// in-place upgrade: the home's guest rootfs copy, disks and provider database were made
/// by the recorded release and are qualified only with it. Nothing is changed or removed;
/// the home stays usable by a build that pins the recorded release.
fn pin_changed(pin: &TreePin, recorded: &Artifact) -> CandidateError {
    if pin.upgrades(recorded) {
        return CandidateError::new(
            "provider_pin_changed",
            format!(
                "This candidate home was prepared with {} {}; this executor pins {} {}, a rebuild of the same release that native setup applies in place. With the runtime stopped (runtime down --json), run runtime setup --accept-downloads (hack native setup); it keeps this home's volumes and project state.",
                pin.label, recorded.version, pin.label, pin.version
            ),
        );
    }
    CandidateError::new(
        "provider_pin_changed",
        format!(
            "This candidate home was prepared with {} {}; this executor pins {} {}. A provider pin change needs a fresh candidate home: prepare one with the pinned archive. This home, its volumes and its prepared tree are unchanged. Use the native executor from the release that pins {} and started this pool to run runtime down --json on this home. Preserve this home for its retained data, then prepare a fresh home. There is no in-place provider upgrade.",
            pin.label, recorded.version, pin.label, pin.version, recorded.version
        ),
    )
}

/// Refuse preparation in a home whose record names another pin, before any staging.
fn refuse_other_pin(providers: &Path, pin: &TreePin) -> Result<(), CandidateError> {
    let record = providers.join(pin.record);
    if !record.try_exists().map_err(io)? {
        return Ok(());
    }
    let recorded: Artifact = state::read(&record)?;
    if recorded.version != pin.version || recorded.archive_sha256 != pin.archive_sha256 {
        return Err(pin_changed(pin, &recorded));
    }
    Ok(())
}

pub const ENGINE_SHA256: &str = "d1d9cb857c32c596ea96a9ca6b25d13621a97c83511e667868a33a320b2a707f";
pub const ENGINE_VERSION: &str = "29.5.2";
pub fn engine_root(candidate: &Candidate) -> PathBuf {
    candidate
        .state_root
        .join("providers/docker-29.5.2-linux-arm64")
}

pub fn prepare_engine(candidate: &Candidate, archive: &Path) -> Result<Artifact, CandidateError> {
    if digest(archive)? != ENGINE_SHA256 {
        return Err(CandidateError::new(
            "artifact_digest_mismatch",
            "Docker engine archive does not match the pinned SHA-256.",
        ));
    }
    let _lock = state::Lock::acquire(&candidate.state_root.join("run/smolvm"))?;
    let providers = candidate.state_root.join("providers");
    state::private_directory(&providers)?;
    refuse_other_pin(&providers, &ENGINE)?;
    if engine_root(candidate).try_exists().map_err(io)? {
        return verify_engine(candidate);
    }
    let staging = providers.join("docker-installing");
    state::private_directory(&staging)?;
    let owned_archive = staging.join("release.tgz");
    copy_retained_archive(archive, &owned_archive)?;
    if digest(&owned_archive)? != ENGINE_SHA256 {
        return Err(CandidateError::new(
            "artifact_digest_mismatch",
            "Engine archive changed during preparation; staging retained.",
        ));
    }
    run(
        clean_command(Path::new("/usr/bin/tar"))
            .arg("-xzf")
            .arg(&owned_archive)
            .arg("-C")
            .arg(&staging),
        Duration::from_secs(60),
    )?;
    let extracted = staging.join(ENGINE.extracted);
    prune_extracted(&extracted, &ENGINE)?;
    let artifact = Artifact {
        version: ENGINE_VERSION.into(),
        archive_sha256: ENGINE_SHA256.into(),
        tree_sha256: tree_digest(&extracted)?,
    };
    fs::rename(extracted, engine_root(candidate)).map_err(io)?;
    state::write(&providers.join("docker.json"), &artifact)?;
    Ok(artifact)
}

pub fn verify_engine(candidate: &Candidate) -> Result<Artifact, CandidateError> {
    verify_tree(candidate, &ENGINE)
}

/// A provider tree that preparation extracted from a pinned archive and whose archive
/// it retained in its staging directory, so the tree can be re-prepared later.
pub(super) struct TreePin {
    label: &'static str,
    version: &'static str,
    archive_sha256: &'static str,
    /// The prepared tree under `providers/`.
    directory: &'static str,
    /// The archive's top-level directory as extracted.
    extracted: &'static str,
    /// The tree's preparation record under `providers/`.
    record: &'static str,
    /// Preparation's staging directory under `providers/`; it retains the archive.
    staging: &'static str,
    archive: &'static str,
    /// The executable whose code signature preparation checks, if any.
    signed: Option<&'static str>,
    /// The fixed refusal for a changed tree; it names the repair.
    changed: &'static str,
    /// Earlier pins of this tree that [`upgrade_tree`] replaces in place. See [`Predecessor`].
    upgrades_from: &'static [Predecessor],
    /// Top-level regular files of the extracted tree that Hack never uses and does not
    /// publish: preparation, repair and upgrade remove them right after extraction, before
    /// the tree digest is taken, so the recorded digest names the pruned tree. The retained
    /// archive keeps them, so every re-extraction is reproducible. A home prepared before an
    /// entry was added to this list recorded the unpruned tree; repair reproduces that record
    /// as it is (see [`repair_tree`]), it never rewrites records.
    pruned: &'static [&'static str],
}

/// An earlier pin a home may have been prepared with that this executor upgrades in place.
///
/// Only a build of the same upstream release whose changes are confined to host-side files
/// qualifies: the guest root filesystem, the disk templates, the agent protocol and every
/// format of the state a home keeps under `run/` must be byte-for-byte the predecessor's,
/// so nothing a home derived from the predecessor's tree is invalidated by the upgrade.
/// [`upgrade_tree`] re-checks the guest inputs against the prepared tree before it swaps.
/// Any other pin change still needs a fresh home ([`pin_changed`]).
#[derive(Clone, Copy, Debug)]
pub(super) struct Predecessor {
    pub version: &'static str,
    pub archive_sha256: &'static str,
}

impl TreePin {
    pub(super) fn record_name(&self) -> &'static str {
        self.record
    }

    fn upgrades(&self, recorded: &Artifact) -> bool {
        self.upgrades_from.iter().any(|from| {
            recorded.version == from.version && recorded.archive_sha256 == from.archive_sha256
        })
    }
}

/// The guest inputs of a provider tree that a home derives state from: the agent root
/// filesystem it copies into each pool and the disk templates expanded from it. An in-place
/// upgrade must leave all of them unchanged.
const GUEST_TEMPLATES: [&str; 2] = ["storage-template.ext4.zst", "overlay-template.ext4.zst"];

pub(super) const ENGINE: TreePin = TreePin {
    label: "Docker engine",
    version: ENGINE_VERSION,
    archive_sha256: ENGINE_SHA256,
    directory: "docker-29.5.2-linux-arm64",
    extracted: "docker",
    record: "docker.json",
    staging: "docker-installing",
    archive: "release.tgz",
    signed: None,
    changed: "Prepared Docker engine changed; refusing execution. With the runtime stopped, run runtime repair-provider-tree to re-prepare it from the verified retained archive; runtime state and volumes are kept.",
    upgrades_from: &[],
    // The static engine archive ships containerd's `ctr` debugging client (20 MiB), which no
    // Hack host or guest path runs: the guest starts `dockerd` and `containerd` and uses the
    // `docker` client, `runc`, the shim, `docker-init` and `docker-proxy`.
    pruned: &["ctr"],
};

/// Remove the pin's [`TreePin::pruned`] entries from a freshly extracted tree. Each entry is
/// expected as a top-level regular file (never a symlink); a missing entry is fine (an archive
/// variant without it), anything else refuses, since the archive then is not the pinned one.
fn prune_extracted(extracted: &Path, pin: &TreePin) -> Result<(), CandidateError> {
    for name in pin.pruned {
        let path = extracted.join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => fs::remove_file(&path).map_err(io)?,
            Ok(_) => {
                return Err(CandidateError::new(
                    "artifact_invalid",
                    "Pruned provider tree entry is not a regular file; refusing the extracted tree.",
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io(error)),
        }
    }
    Ok(())
}

/// The outcome of re-preparing one prepared provider tree.
#[derive(Debug, Serialize)]
pub struct TreeRepair {
    pub provider: &'static str,
    pub version: String,
    pub tree_sha256: String,
    /// `false` when the prepared tree already matched its record; nothing changed.
    pub repaired: bool,
    /// The changed tree's new name under `providers/`. It is retained, never deleted.
    pub retained_changed_tree: Option<String>,
}

fn repair_refused(code: &'static str, message: &'static str) -> CandidateError {
    CandidateError::new(code, message)
}

/// Keep newly retained archives acceptable to repair regardless of a permissive umask.
fn copy_retained_archive(source: &Path, destination: &Path) -> Result<(), CandidateError> {
    let mut source = File::open(source).map_err(io)?;
    let mut destination = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(destination)
        .map_err(io)?;
    std::io::copy(&mut source, &mut destination).map_err(io)?;
    destination.sync_all().map_err(io)
}

/// The archive preparation retained, when it is still an owned regular file in an
/// owned directory that no other user can write.
fn retained_archive(providers: &Path, pin: &TreePin) -> Result<PathBuf, CandidateError> {
    let staging = providers.join(pin.staging);
    let archive = staging.join(pin.archive);
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    for (path, directory) in [(&staging, true), (&archive, false)] {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(repair_refused(
                    "provider_repair_unavailable",
                    "No retained provider archive to repair from; prepare a fresh candidate home.",
                ));
            }
            Err(error) => return Err(io(error)),
        };
        let kind = if directory {
            metadata.is_dir()
        } else {
            metadata.is_file() && metadata.nlink() == 1
        };
        if !kind || metadata.uid() != uid || metadata.mode() & 0o022 != 0 {
            return Err(repair_refused(
                "foreign_state",
                "Retained provider archive is not an owned regular file in an owned directory.",
            ));
        }
    }
    Ok(archive)
}

fn nonce() -> Result<String, CandidateError> {
    let mut random = [0_u8; 8];
    File::open("/dev/urandom")
        .map_err(io)?
        .read_exact(&mut random)
        .map_err(io)?;
    Ok(random.iter().map(|b| format!("{b:02x}")).collect())
}

fn sync_directory(path: &Path) -> Result<(), CandidateError> {
    File::open(path).map_err(io)?.sync_all().map_err(io)
}

/// Re-prepare one prepared provider tree that something outside Hack changed.
///
/// The caller holds the provider lock with the runtime stopped, so nothing executes
/// from the tree. The repair re-proves the tree from scratch: the preparation record
/// must match this executor's pin, the retained archive must be an owned regular file
/// whose SHA-256 is the pin, its owned copy is hashed again before extraction, and the
/// fresh extraction (signature checked, as preparation does) must hash to the recorded
/// tree digest. Only then is the changed tree renamed aside, retained and never
/// deleted, and the fresh tree renamed into place. Runtime state, disks and volumes
/// live under `run/` and are untouched. A failed repair keeps its private staging.
///
/// `None` means the tree was never prepared; an intact tree is reported unchanged.
pub(super) fn repair_tree(
    candidate: &Candidate,
    pin: &TreePin,
    _stopped: &state::Lock,
) -> Result<Option<TreeRepair>, CandidateError> {
    let providers = candidate.state_root.join("providers");
    let record = providers.join(pin.record);
    if !record.try_exists().map_err(io)? {
        return Ok(None);
    }
    state::check_private_directory(&providers)?;
    let recorded: Artifact = state::read(&record)?;
    if recorded.version != pin.version || recorded.archive_sha256 != pin.archive_sha256 {
        return Err(pin_changed(pin, &recorded));
    }
    let prepared = providers.join(pin.directory);
    let present = match fs::symlink_metadata(&prepared) {
        Ok(metadata) if metadata.is_dir() => true,
        Ok(_) => {
            return Err(repair_refused(
                "foreign_state",
                "Prepared provider tree is not a directory; repair refused.",
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(io(error)),
    };
    let report = |repaired, retained_changed_tree| TreeRepair {
        provider: pin.label,
        version: recorded.version.clone(),
        tree_sha256: recorded.tree_sha256.clone(),
        repaired,
        retained_changed_tree,
    };
    if present {
        reject_aliased_state(&prepared)?;
        // A tree that cannot even be hashed (for example a new special file) is changed.
        if tree_digest(&prepared).ok().as_deref() == Some(recorded.tree_sha256.as_str()) {
            return Ok(Some(report(false, None)));
        }
    }
    let archive = retained_archive(&providers, pin)?;
    if digest(&archive)? != pin.archive_sha256 {
        return Err(repair_refused(
            "artifact_digest_mismatch",
            "Retained provider archive does not match the pinned SHA-256; repair refused.",
        ));
    }
    let nonce = nonce()?;
    let work = providers.join(format!("{}-repairing-{nonce}", pin.directory));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&work)
        .map_err(io)?;
    let owned = work.join(pin.archive);
    let mut source = File::open(&archive).map_err(io)?;
    let mut destination = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&owned)
        .map_err(io)?;
    std::io::copy(&mut source, &mut destination).map_err(io)?;
    destination.sync_all().map_err(io)?;
    drop(destination);
    // Rehash the owned copy to close replacement between the check and extraction.
    if digest(&owned)? != pin.archive_sha256 {
        return Err(repair_refused(
            "artifact_digest_mismatch",
            "Retained provider archive changed during repair; repair staging retained.",
        ));
    }
    run(
        clean_command(Path::new("/usr/bin/tar"))
            .arg("-xzf")
            .arg(&owned)
            .arg("-C")
            .arg(&work),
        Duration::from_secs(60),
    )?;
    let extracted = work.join(pin.extracted);
    if let Some(executable) = pin.signed {
        run(
            clean_command(Path::new("/usr/bin/codesign"))
                .args(["--verify", "--strict"])
                .arg(extracted.join(executable)),
            Duration::from_secs(10),
        )?;
    }
    // The record names either the pruned tree (prepared by this executor or a later one) or,
    // for a home prepared before an entry joined `pruned`, the unpruned tree. Repair
    // reproduces the recorded tree and never rewrites the record, so the unpruned tree is
    // accepted first; otherwise the entries are pruned and the tree must then match.
    if tree_digest(&extracted)? != recorded.tree_sha256 {
        prune_extracted(&extracted, pin)?;
        if tree_digest(&extracted)? != recorded.tree_sha256 {
            return Err(repair_refused(
                "artifact_digest_mismatch",
                "Re-extracted provider tree does not match its recorded digest; repair staging retained.",
            ));
        }
    }
    let retained = if present {
        let name = format!("{}-changed-{nonce}", pin.directory);
        fs::rename(&prepared, providers.join(&name)).map_err(io)?;
        Some(name)
    } else {
        None
    };
    fs::rename(&extracted, &prepared).map_err(io)?;
    sync_directory(&providers)?;
    // Only this repair's owned archive copy and its now-empty directory; never recursive.
    let _ = fs::remove_file(&owned);
    let _ = fs::remove_dir(&work);
    verify_tree(candidate, pin)?;
    Ok(Some(report(true, retained)))
}

/// The outcome of upgrading one prepared provider tree in place.
#[derive(Debug, Serialize)]
pub struct TreeUpgrade {
    pub provider: &'static str,
    /// The version the home recorded before this call.
    pub from_version: String,
    pub version: &'static str,
    pub tree_sha256: String,
    /// `false` when the home already recorded this executor's pin; nothing changed.
    pub upgraded: bool,
    /// The previous tree's name under `providers/` when it was kept: its content was not
    /// the tree Hack prepared (something outside Hack changed it), so it is retained for
    /// inspection, or its removal failed. Never deleted by Hack afterwards.
    pub retained_previous_tree: Option<String>,
}

/// Whether this home's preparation record names a [`Predecessor`] of `pin`, so that
/// [`upgrade_tree`] applies. Record-level: hashes nothing, takes no lock, creates nothing.
/// A missing, aliased or unreadable record is `false`; the caller's ordinary checks
/// classify it.
pub(super) fn upgrade_pending(
    candidate: &Candidate,
    pin: &TreePin,
) -> Result<bool, CandidateError> {
    let providers = candidate.state_root.join("providers");
    let record = providers.join(pin.record);
    match fs::symlink_metadata(&record) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(io(error)),
    }
    if reject_aliased_state(&providers).is_err() {
        return Ok(false);
    }
    Ok(state::read::<Artifact>(&record).is_ok_and(|recorded| pin.upgrades(&recorded)))
}

/// Refuse unless `fresh` carries exactly the guest inputs of `prepared` (see
/// [`GUEST_TEMPLATES`]): the agent root filesystem every pool copies and the disk templates.
fn guest_inputs_match(prepared: &Path, fresh: &Path) -> Result<(), CandidateError> {
    let refused = |what: &str| {
        CandidateError::new(
            "provider_upgrade_incompatible",
            format!(
                "The pinned provider archive's {what} differs from this home's prepared tree, so an in-place upgrade could invalidate state the home derived from it. Nothing was changed; prepare a fresh native home."
            ),
        )
    };
    if rootfs_digest(&prepared.join("agent-rootfs"), None).ok()
        != Some(rootfs_digest(&fresh.join("agent-rootfs"), None)?)
    {
        return Err(refused("agent root filesystem"));
    }
    for name in GUEST_TEMPLATES {
        if digest(&prepared.join(name)).ok() != digest(&fresh.join(name)).ok() {
            return Err(refused(name));
        }
    }
    Ok(())
}

/// Remove a provider tree this upgrade moved aside. Extracted guest directories may be
/// read-only, so owner write permission is added first; symlinks are never followed.
fn remove_previous_tree(path: &Path) -> std::io::Result<()> {
    fn writable(path: &Path) -> std::io::Result<()> {
        let metadata = fs::symlink_metadata(path)?;
        if metadata.is_dir() {
            fs::set_permissions(
                path,
                fs::Permissions::from_mode(metadata.permissions().mode() | 0o700),
            )?;
            for entry in fs::read_dir(path)? {
                writable(&entry?.path())?;
            }
        }
        Ok(())
    }
    writable(path)?;
    fs::remove_dir_all(path)
}

/// Upgrade a home prepared with a [`Predecessor`] of `pin` to `pin`, in place, from the
/// pinned `archive`.
///
/// The caller holds the provider lock with the runtime stopped, so nothing executes from the
/// tree. The archive must hash to the pin; its owned copy is hashed again before extraction,
/// and the fresh tree's signature is checked as preparation does. The fresh tree must carry
/// the prepared tree's guest inputs unchanged ([`guest_inputs_match`]). Then the prepared
/// tree is renamed aside, the fresh tree renamed into place, the archive retained in the
/// tree's staging directory (so `runtime repair-provider-tree` works under the new pin) and
/// the record rewritten last. Runtime state, disks, volumes and the pool's own root
/// filesystem copy under `run/` are untouched. The previous tree is then removed only when
/// it hashes to the tree Hack prepared; a changed tree, or one whose removal fails, is kept
/// aside as `<tree>-previous-<id>` and reported, never fatal.
///
/// Interruption is safe to retry: until the record is rewritten the home still names the
/// predecessor, and a retry re-extracts and swaps whatever tree is in place. A failed check
/// changes nothing and keeps its private `-upgrading-` staging directory.
pub(super) fn upgrade_tree(
    candidate: &Candidate,
    pin: &TreePin,
    archive: &Path,
    _stopped: &state::Lock,
) -> Result<TreeUpgrade, CandidateError> {
    let providers = candidate.state_root.join("providers");
    state::check_private_directory(&providers)?;
    let recorded: Artifact = state::read(&providers.join(pin.record))?;
    let report = |upgraded, tree_sha256, retained_previous_tree| TreeUpgrade {
        provider: pin.label,
        from_version: recorded.version.clone(),
        version: pin.version,
        tree_sha256,
        upgraded,
        retained_previous_tree,
    };
    if recorded.version == pin.version && recorded.archive_sha256 == pin.archive_sha256 {
        return Ok(report(false, recorded.tree_sha256.clone(), None));
    }
    if !pin.upgrades(&recorded) {
        return Err(pin_changed(pin, &recorded));
    }
    if digest(archive)? != pin.archive_sha256 {
        return Err(CandidateError::new(
            "artifact_digest_mismatch",
            "Provider archive does not match the pinned SHA-256; nothing was changed.",
        ));
    }
    let nonce = nonce()?;
    let work = providers.join(format!("{}-upgrading-{nonce}", pin.directory));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&work)
        .map_err(io)?;
    let owned = work.join(pin.archive);
    copy_retained_archive(archive, &owned)?;
    if digest(&owned)? != pin.archive_sha256 {
        return Err(CandidateError::new(
            "artifact_digest_mismatch",
            "Provider archive changed during the upgrade; upgrade staging retained.",
        ));
    }
    run(
        clean_command(Path::new("/usr/bin/tar"))
            .arg("-xzf")
            .arg(&owned)
            .arg("-C")
            .arg(&work),
        Duration::from_secs(60),
    )?;
    let extracted = work.join(pin.extracted);
    if let Some(executable) = pin.signed {
        run(
            clean_command(Path::new("/usr/bin/codesign"))
                .args(["--verify", "--strict"])
                .arg(extracted.join(executable)),
            Duration::from_secs(10),
        )?;
    }
    let prepared = providers.join(pin.directory);
    let present = match fs::symlink_metadata(&prepared) {
        Ok(metadata) if metadata.is_dir() => true,
        Ok(_) => {
            return Err(CandidateError::new(
                "foreign_state",
                "Prepared provider tree is not a directory; upgrade refused.",
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(io(error)),
    };
    if present {
        reject_aliased_state(&prepared)?;
        guest_inputs_match(&prepared, &extracted)?;
    }
    prune_extracted(&extracted, pin)?;
    let tree_sha256 = tree_digest(&extracted)?;
    // The previous tree is removed only when its content is proven to be one Hack prepared:
    // the predecessor's recorded tree, or this pin's tree left by an interrupted upgrade.
    // Anything else (a file added or a library changed outside Hack) is kept and reported.
    let previous_is_prepared = present
        && tree_digest(&prepared)
            .is_ok_and(|digest| digest == recorded.tree_sha256 || digest == tree_sha256);
    let previous = if present {
        let name = format!("{}-previous-{nonce}", pin.directory);
        fs::rename(&prepared, providers.join(&name)).map_err(io)?;
        Some(name)
    } else {
        None
    };
    fs::rename(&extracted, &prepared).map_err(io)?;
    let staging = providers.join(pin.staging);
    state::private_directory(&staging)?;
    fs::rename(&owned, staging.join(pin.archive)).map_err(io)?;
    sync_directory(&staging)?;
    sync_directory(&providers)?;
    state::write(
        &providers.join(pin.record),
        &Artifact {
            version: pin.version.into(),
            archive_sha256: pin.archive_sha256.into(),
            tree_sha256: tree_sha256.clone(),
        },
    )?;
    // Only this upgrade's now-empty directory; never recursive.
    let _ = fs::remove_dir(&work);
    let retained = previous.filter(|name| {
        !previous_is_prepared || remove_previous_tree(&providers.join(name)).is_err()
    });
    verify_tree(candidate, pin)?;
    Ok(report(true, tree_sha256, retained))
}

/// Pinned standalone BuildKit client for native image builds.
///
/// The release asset is a single Developer ID signed `darwin-arm64` executable that runs
/// on the host against the guest engine's forwarded private socket. Its bytes are pinned
/// by SHA-256 in `provider-pins.json`; preparation copies it into owned private state, so
/// the caller's file is never executed, and every later use re-verifies the prepared tree.
pub const BUILDER_SHA256: &str = "e5040acdaac1a349de84c0e7a80c861a368e0d141bf7260e1fd9a74b16749477";
pub const BUILDER_VERSION: &str = "0.34.1";
const BUILDER: BinaryPin = BinaryPin {
    label: "BuildKit client",
    version: BUILDER_VERSION,
    sha256: BUILDER_SHA256,
    directory: "buildx-0.34.1-darwin-arm64",
    executable: "docker-buildx",
    record: "buildx.json",
    staging: "buildx-installing",
    verify_signature: true,
    not_prepared: BUILDER_NOT_PREPARED_MESSAGE,
};

/// One pinned single-file provider executable and where its prepared tree lives.
pub(super) struct BinaryPin {
    label: &'static str,
    version: &'static str,
    sha256: &'static str,
    directory: &'static str,
    executable: &'static str,
    record: &'static str,
    staging: &'static str,
    verify_signature: bool,
    /// The fixed refusal for a home that never prepared this executable; it names the fix.
    not_prepared: &'static str,
}

fn binary_root(candidate: &Candidate, pin: &BinaryPin) -> PathBuf {
    candidate.state_root.join("providers").join(pin.directory)
}

/// Prepare the pinned BuildKit client from a caller-supplied copy of its release asset.
///
/// No state is created unless the file matches the pin. An existing prepared tree is
/// re-verified and reused, never overwritten. An interrupted preparation leaves its
/// private staging directory in place and refuses until it is inspected.
pub fn prepare_builder(candidate: &Candidate, binary: &Path) -> Result<Artifact, CandidateError> {
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return Err(CandidateError::new(
            "unsupported_host",
            "This pinned artifact requires Apple Silicon macOS.",
        ));
    }
    prepare_binary(candidate, binary, &BUILDER)
}

/// The prepared BuildKit client executable. Callers run it only after `verify_builder`.
pub fn builder_executable(candidate: &Candidate) -> PathBuf {
    binary_root(candidate, &BUILDER).join(BUILDER.executable)
}

/// Verify the prepared BuildKit client before any use. A home that never prepared it
/// is refused with [`BUILDER_NOT_PREPARED`]; a prepared client that changed keeps the
/// `artifact_digest_mismatch` refusal.
pub fn verify_builder(candidate: &Candidate) -> Result<Artifact, CandidateError> {
    verify_binary(candidate, &BUILDER)
}

/// Whether the prepared BuildKit client verifies: `false` for a home that never
/// prepared it, an error for a prepared client that changed.
pub fn builder_prepared(candidate: &Candidate) -> Result<bool, CandidateError> {
    match verify_builder(candidate) {
        Ok(_) => Ok(true),
        Err(error) if error.code == BUILDER_NOT_PREPARED => Ok(false),
        Err(error) => Err(error),
    }
}

/// The refusal code for a native home whose image builder was never prepared. Setup
/// adds the builder to such a home; nothing else in the home is wrong.
pub const BUILDER_NOT_PREPARED: &str = "builder_not_prepared";

/// Fixed text: the frontend shows it to the user as written, so it names the remedy.
const BUILDER_NOT_PREPARED_MESSAGE: &str = "The image builder is not installed in this native home, so no image was built. Run hack native setup --accept-downloads to add it (runtime setup --accept-downloads with the executor). Offline, add --builder <pinned builder file> to the offline setup inputs, or run runtime prepare-builder --archive <pinned builder file>.";

/// What a record-level look at the image builder found. It hashes nothing and takes no
/// lock, so it guides setup and diagnostics only; every build still verifies the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BuilderState {
    /// The record names this executor's pin and the prepared executable is present.
    Prepared,
    /// The record or the prepared directory is absent; setup can add the builder.
    NotPrepared,
    /// Something is there that the record and this executor's pin do not describe.
    Changed,
}

/// The record-level state of the pinned BuildKit client in this home.
pub fn builder_state(candidate: &Candidate) -> Result<BuilderState, CandidateError> {
    binary_state(candidate, &BUILDER)
}

/// The image builder's prepared directory and its record, as paths under the native
/// home. They are what a user removes to replace a builder that changed; setup never
/// removes them itself.
pub fn builder_paths() -> [String; 2] {
    [BUILDER.directory, BUILDER.record].map(|name| format!(".hack-local/providers/{name}"))
}

fn binary_state(candidate: &Candidate, pin: &BinaryPin) -> Result<BuilderState, CandidateError> {
    let root = binary_root(candidate, pin);
    reject_aliased_state(&root)?;
    let record = candidate.state_root.join("providers").join(pin.record);
    if !present(&record)? || !present(&root)? {
        return Ok(BuilderState::NotPrepared);
    }
    let Ok(artifact) = state::read::<Artifact>(&record) else {
        return Ok(BuilderState::Changed);
    };
    let executable = match fs::symlink_metadata(root.join(pin.executable)) {
        Ok(metadata) => metadata.is_file(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(io(error)),
    };
    Ok(
        if executable && artifact.version == pin.version && artifact.archive_sha256 == pin.sha256 {
            BuilderState::Prepared
        } else {
            BuilderState::Changed
        },
    )
}

/// Whether anything, a dangling symlink included, has this name.
fn present(path: &Path) -> Result<bool, CandidateError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io(error)),
    }
}

fn binary_mismatch(pin: &BinaryPin, detail: &str) -> CandidateError {
    CandidateError::new(
        "artifact_digest_mismatch",
        format!("{} {detail}", pin.label),
    )
}

pub(super) fn prepare_binary(
    candidate: &Candidate,
    source: &Path,
    pin: &BinaryPin,
) -> Result<Artifact, CandidateError> {
    // A FIFO or device would block or stream; only a regular file is hashed.
    if !fs::metadata(source).map_err(io)?.is_file() || digest(source)? != pin.sha256 {
        return Err(binary_mismatch(
            pin,
            "file does not match the pinned SHA-256.",
        ));
    }
    let _lock = state::Lock::acquire(&candidate.state_root.join("run/smolvm"))?;
    let providers = candidate.state_root.join("providers");
    state::private_directory(&providers)?;
    discard_interrupted_record(&providers.join(pin.record))?;
    if binary_root(candidate, pin).try_exists().map_err(io)? {
        record_interrupted_binary(candidate, pin)?;
        return verify_binary(candidate, pin);
    }
    let staging = providers.join(pin.staging);
    state::private_directory(&staging)?;
    let prepared = staging.join(pin.directory);
    // Non-recursive and exclusive: a leftover from an interrupted run is retained, not reused.
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&prepared)
        .map_err(io)?;
    let owned = prepared.join(pin.executable);
    let mut input = File::open(source).map_err(io)?;
    let mut output = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o700)
        .open(&owned)
        .map_err(io)?;
    std::io::copy(&mut input, &mut output).map_err(io)?;
    output.sync_all().map_err(io)?;
    drop(output);
    // Rehash the owned copy to close source replacement between the check and the copy.
    if digest(&owned)? != pin.sha256 {
        return Err(binary_mismatch(
            pin,
            "file changed during preparation; staging retained.",
        ));
    }
    fs::set_permissions(&owned, fs::Permissions::from_mode(0o700)).map_err(io)?;
    if pin.verify_signature {
        run(
            clean_command(Path::new("/usr/bin/codesign"))
                .args(["--verify", "--strict"])
                .arg(&owned),
            Duration::from_secs(10),
        )?;
    }
    // The record names the tree the pin describes, never what a later read of the staged
    // file returns: bytes that replace it after the check above cannot enter the record.
    // The staged tree must already be that tree, or nothing is published.
    let artifact = Artifact {
        version: pin.version.into(),
        archive_sha256: pin.sha256.into(),
        tree_sha256: pinned_tree_digest(pin),
    };
    if tree_digest(&prepared)? != artifact.tree_sha256 {
        return Err(binary_mismatch(
            pin,
            "file changed during preparation; staging retained.",
        ));
    }
    fs::rename(&prepared, binary_root(candidate, pin)).map_err(io)?;
    state::write(&providers.join(pin.record), &artifact)?;
    // Only the now-empty staging directory; never recursive.
    let _ = fs::remove_dir(&staging);
    Ok(artifact)
}

/// The tree digest of exactly what preparation publishes: one regular file with the
/// executable's name, mode 0700 and the pinned bytes. It is [`rootfs_digest`] of that
/// one-entry tree (entry name, mode, kind, content digest), computed from the pin alone.
/// A record that carries it accepts only that tree, whatever is on disk when it is
/// written. `the_pinned_tree_digest_is_the_digest_of_a_prepared_tree` keeps the two equal.
fn pinned_tree_digest(pin: &BinaryPin) -> String {
    /// A regular file (`S_IFREG`) with owner-only read, write and execute.
    const EXECUTABLE_MODE: u32 = 0o100_700;
    let mut hash = Sha256::new();
    hash.update((pin.executable.len() as u64).to_le_bytes());
    hash.update(pin.executable.as_bytes());
    hash.update(EXECUTABLE_MODE.to_le_bytes());
    hash.update(b"file");
    hash.update(pin.sha256);
    format!("{:x}", crate::Hex(hash.finalize()))
}

/// Whether a prepared directory's own metadata is what preparation publishes: a real
/// directory, owned by this user, with the private mode 0700.
fn published_directory(is_directory: bool, owner: u32, mode: u32, user: u32) -> bool {
    is_directory && owner == user && mode & 0o7777 == 0o700
}

/// Whether a prepared directory that has no record is exactly what preparation
/// publishes: a private directory of this user holding only the owned, private, singly
/// linked executable whose bytes are the pin. Read-only; nothing is changed either way.
fn unrecorded_binary_is_pinned(root: &Path, pin: &BinaryPin) -> Result<bool, CandidateError> {
    // SAFETY: geteuid has no preconditions.
    let user = unsafe { libc::geteuid() };
    let directory = fs::symlink_metadata(root).map_err(io)?;
    if !published_directory(directory.is_dir(), directory.uid(), directory.mode(), user) {
        return Ok(false);
    }
    let mut entries = fs::read_dir(root).map_err(io)?;
    let only = match (entries.next(), entries.next()) {
        (Some(entry), None) => entry.map_err(io)?,
        _ => return Ok(false),
    };
    let metadata = fs::symlink_metadata(only.path()).map_err(io)?;
    Ok(only.file_name() == pin.executable
        && metadata.is_file()
        && metadata.nlink() == 1
        && metadata.uid() == user
        && metadata.mode() & 0o7777 == 0o700
        && digest(&only.path())? == pin.sha256)
}

/// Remove the temporary that an interrupted [`state::write`] of this record left. The
/// caller holds the provider lock, which every writer of the record holds, so no writer
/// is live. As for the tree witness, a leftover is removed only if its type, owner, mode
/// and link count are those of our private temporary; anything else is left in place and
/// refuses preparation. A symlink is never followed.
fn discard_interrupted_record(record: &Path) -> Result<(), CandidateError> {
    let pending = record.with_extension("pending");
    let metadata = match fs::symlink_metadata(&pending) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io(error)),
    };
    // SAFETY: geteuid has no preconditions.
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o7777 != 0o600
    {
        return Err(CandidateError::new(
            "foreign_state",
            "A pending provider record is not our private temporary; it was left in place.",
        ));
    }
    fs::remove_file(&pending).map_err(io)
}

#[cfg(test)]
thread_local! {
    /// Test seam: runs once between the pin check of an unrecorded directory and the
    /// write of its record, where another process could replace the executable.
    static BEFORE_RECORD: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn before_record() {
    if let Some(hook) = BEFORE_RECORD.with(|hook| hook.borrow_mut().take()) {
        hook();
    }
}

/// Finish a preparation that stopped between publishing the prepared directory and
/// writing its record. The caller holds the provider lock. The record is written only
/// when the directory is exactly what preparation publishes (see
/// [`unrecorded_binary_is_pinned`]), which preparation published only after its
/// signature check. The record carries the tree digest the pin describes, not a second
/// read of the directory, so an executable replaced after the check is refused by the
/// verification that follows and by every later one. A directory holding anything else
/// was changed and is refused; it is never repaired, re-permissioned or removed here.
fn record_interrupted_binary(candidate: &Candidate, pin: &BinaryPin) -> Result<(), CandidateError> {
    let providers = candidate.state_root.join("providers");
    let record = providers.join(pin.record);
    if present(&record)? {
        return Ok(());
    }
    let root = binary_root(candidate, pin);
    reject_aliased_state(&root)?;
    if !unrecorded_binary_is_pinned(&root, pin)? {
        return Err(binary_mismatch(
            pin,
            "prepared tree changed; refusing execution.",
        ));
    }
    #[cfg(test)]
    before_record();
    state::write(
        &record,
        &Artifact {
            version: pin.version.into(),
            archive_sha256: pin.sha256.into(),
            tree_sha256: pinned_tree_digest(pin),
        },
    )?;
    // Only the interrupted run's now-empty staging directory; never recursive.
    let _ = fs::remove_dir(providers.join(pin.staging));
    Ok(())
}

pub(super) fn verify_binary(
    candidate: &Candidate,
    pin: &BinaryPin,
) -> Result<Artifact, CandidateError> {
    let root = binary_root(candidate, pin);
    reject_aliased_state(&root)?;
    let record = candidate.state_root.join("providers").join(pin.record);
    // Never prepared, or a preparation that setup can finish: say so and name the fix
    // instead of reporting the missing file. A directory without a record that is not
    // what preparation publishes was changed: preparing again would refuse it too.
    if !present(&root)? {
        return Err(CandidateError::new(BUILDER_NOT_PREPARED, pin.not_prepared));
    }
    if !present(&record)? {
        return Err(if unrecorded_binary_is_pinned(&root, pin)? {
            CandidateError::new(BUILDER_NOT_PREPARED, pin.not_prepared)
        } else {
            binary_mismatch(pin, "prepared tree changed; refusing execution.")
        });
    }
    let artifact: Artifact = state::read(&record)?;
    let executable = match fs::symlink_metadata(root.join(pin.executable)) {
        Ok(metadata) => metadata.is_file(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(io(error)),
    };
    if artifact.version != pin.version
        || artifact.archive_sha256 != pin.sha256
        || !executable
        || artifact.tree_sha256 != tree_digest(&root)?
    {
        return Err(binary_mismatch(
            pin,
            "prepared tree changed; refusing execution.",
        ));
    }
    Ok(artifact)
}

/// A single-file pin for `bytes`, without a signature check: setup and preparation tests
/// run the real preparation and verification against it.
#[cfg(test)]
pub(super) fn test_binary_pin(bytes: &[u8]) -> BinaryPin {
    let sha256: &'static str =
        Box::leak(format!("{:x}", crate::Hex(Sha256::digest(bytes))).into_boxed_str());
    BinaryPin {
        label: "Test client",
        version: "1.2.3",
        sha256,
        directory: "test-client-1.2.3",
        executable: "test-client",
        record: "test-client.json",
        staging: "test-client-installing",
        verify_signature: false,
        not_prepared: "Test client is not prepared.",
    }
}

/// The image builder's directory and record under the real pin, with placeholder bytes:
/// enough for the record-level [`builder_state`], never for [`verify_builder`].
#[cfg(test)]
pub(super) fn recorded_builder_fixture(candidate: &Candidate) {
    let providers = candidate.state_root.join("providers");
    state::private_directory(&binary_root(candidate, &BUILDER)).unwrap();
    fs::write(builder_executable(candidate), b"placeholder").unwrap();
    let artifact = Artifact {
        version: BUILDER.version.into(),
        archive_sha256: BUILDER.sha256.into(),
        tree_sha256: "a".repeat(64),
    };
    state::write(&providers.join(BUILDER.record), &artifact).unwrap();
}

/// Prepared-tree fixtures with nested empty directories, laid out exactly as preparation
/// leaves state: the retained archive in staging, the tree and its record.
#[cfg(test)]
pub(super) mod tree_fixture {
    use super::*;

    const TEST_DIRECTORY: &str = "test-tree-1.0.0";
    /// Empty directories, as in a guest root filesystem, that cleanup tools prune.
    const EMPTY: [&str; 6] = [
        "agent-rootfs/dev",
        "agent-rootfs/proc",
        "agent-rootfs/tmp",
        "agent-rootfs/etc/init.d",
        "agent-rootfs/etc/periodic/daily",
        "agent-rootfs/etc/periodic/weekly",
    ];

    fn populate(tree: &Path) {
        for directory in EMPTY {
            fs::create_dir_all(tree.join(directory)).unwrap();
        }
        fs::create_dir_all(tree.join("lib")).unwrap();
        fs::write(tree.join("README.txt"), b"fixture provider").unwrap();
        fs::write(tree.join("lib/libfixture.dylib"), b"fixture library").unwrap();
        fs::write(tree.join("provider-bin"), b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(tree.join("provider-bin"), fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("/sbin/init", tree.join("agent-rootfs/init")).unwrap();
    }

    fn tar(arguments: &[&std::ffi::OsStr]) {
        run(
            clean_command(Path::new("/usr/bin/tar")).args(arguments),
            Duration::from_secs(60),
        )
        .unwrap();
    }

    /// A pinned test archive, prepared into `candidate`; returns its pin.
    pub(in crate::provider) fn prepare(candidate: &Candidate, scratch: &Path) -> TreePin {
        let source = scratch.join("archive-source");
        populate(&source.join(TEST_DIRECTORY));
        let archive = scratch.join("fixture-release.tar.gz");
        tar(&[
            "-czf".as_ref(),
            archive.as_os_str(),
            "-C".as_ref(),
            source.as_os_str(),
            TEST_DIRECTORY.as_ref(),
        ]);
        let sha256: &'static str = Box::leak(digest(&archive).unwrap().into_boxed_str());
        let pin = TreePin {
            label: "Test tree",
            version: "1.0.0",
            archive_sha256: sha256,
            directory: TEST_DIRECTORY,
            extracted: TEST_DIRECTORY,
            record: "test-tree.json",
            staging: "test-tree-installing",
            archive: "release.tar.gz",
            signed: None,
            changed: "Prepared test tree changed; refusing execution.",
            upgrades_from: &[],
            pruned: &[],
        };
        let providers = candidate.state_root.join("providers");
        state::private_directory(&providers).unwrap();
        let staging = providers.join(pin.staging);
        fs::DirBuilder::new().mode(0o700).create(&staging).unwrap();
        let retained = staging.join(pin.archive);
        copy_retained_archive(&archive, &retained).unwrap();
        tar(&[
            "-xzf".as_ref(),
            retained.as_os_str(),
            "-C".as_ref(),
            staging.as_os_str(),
        ]);
        let extracted = staging.join(pin.extracted);
        let artifact = Artifact {
            version: pin.version.into(),
            archive_sha256: sha256.into(),
            tree_sha256: tree_digest(&extracted).unwrap(),
        };
        fs::rename(extracted, providers.join(pin.directory)).unwrap();
        state::write(&providers.join(pin.record), &artifact).unwrap();
        verify_tree(candidate, &pin).unwrap();
        pin
    }

    /// Remove every empty directory below `path`, deepest first, as a cleanup tool does.
    pub(in crate::provider) fn prune_empty_directories(path: &Path) -> usize {
        let mut removed = 0;
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                removed += prune_empty_directories(&entry.path());
                if fs::read_dir(entry.path()).unwrap().next().is_none() {
                    fs::remove_dir(entry.path()).unwrap();
                    removed += 1;
                }
            }
        }
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> PathBuf {
        let mut random = [0_u8; 16];
        File::open("/dev/urandom")
            .unwrap()
            .read_exact(&mut random)
            .unwrap();
        let nonce: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("hack-artifact-{nonce}"));
        fs::create_dir(&path).unwrap();
        path
    }
    fn providers(candidate: &Candidate) -> PathBuf {
        candidate.state_root.join("providers")
    }
    fn lease(candidate: &Candidate) -> state::Lock {
        state::Lock::acquire(&candidate.state_root.join("run/smolvm")).unwrap()
    }
    fn repair_staging(candidate: &Candidate) -> Vec<String> {
        fs::read_dir(providers(candidate))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("-repairing-"))
            .collect()
    }

    #[test]
    fn a_home_prepared_under_another_pin_is_refused_by_name_and_left_unchanged() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        let pin = tree_fixture::prepare(&candidate, &root);
        let record_path = providers(&candidate).join(pin.record);
        let mut recorded: Artifact = state::read(&record_path).unwrap();
        recorded.version = "0.9.0".into();
        fs::remove_file(&record_path).unwrap();
        state::write(&record_path, &recorded).unwrap();
        let tree = tree_digest(&providers(&candidate).join(pin.directory)).unwrap();

        for error in [
            verify_tree(&candidate, &pin).unwrap_err(),
            refuse_other_pin(&providers(&candidate), &pin).unwrap_err(),
        ] {
            assert_eq!(error.code, "provider_pin_changed");
            assert!(
                error.message.contains("prepared with Test tree 0.9.0")
                    && error.message.contains("pins Test tree 1.0.0")
                    && error.message.contains("fresh candidate home"),
                "{}",
                error.message
            );
        }
        // A changed archive pin with the same version is the same refusal.
        recorded.version = pin.version.into();
        recorded.archive_sha256 = "0".repeat(64);
        fs::remove_file(&record_path).unwrap();
        state::write(&record_path, &recorded).unwrap();
        assert_eq!(
            verify_tree(&candidate, &pin).unwrap_err().code,
            "provider_pin_changed"
        );
        // Neither refusal changed the prepared tree.
        assert_eq!(
            tree_digest(&providers(&candidate).join(pin.directory)).unwrap(),
            tree
        );
        // A home without a record is not refused.
        fs::remove_file(&record_path).unwrap();
        refuse_other_pin(&providers(&candidate), &pin).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_tree_pruned_of_empty_directories_is_repaired_from_its_retained_archive() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        let pin = tree_fixture::prepare(&candidate, &root);
        let prepared = providers(&candidate).join(pin.directory);
        let record: Artifact = state::read(&providers(&candidate).join(pin.record)).unwrap();
        assert!(tree_fixture::prune_empty_directories(&prepared) >= 6);
        assert_eq!(
            verify_tree(&candidate, &pin).unwrap_err().code,
            "artifact_digest_mismatch"
        );

        let lease = lease(&candidate);
        let repaired = repair_tree(&candidate, &pin, &lease).unwrap().unwrap();
        assert!(repaired.repaired);
        assert_eq!(repaired.tree_sha256, record.tree_sha256);
        verify_tree(&candidate, &pin).unwrap();
        assert!(prepared.join("agent-rootfs/etc/periodic/daily").is_dir());
        // The changed tree is retained aside, never deleted.
        let retained = providers(&candidate).join(repaired.retained_changed_tree.unwrap());
        assert!(retained.join("README.txt").is_file());
        assert!(!retained.join("agent-rootfs/dev").exists());
        // The retained archive stays; this repair's own staging is gone.
        assert!(
            providers(&candidate)
                .join(pin.staging)
                .join(pin.archive)
                .is_file()
        );
        assert!(repair_staging(&candidate).is_empty());
        let after: Artifact = state::read(&providers(&candidate).join(pin.record)).unwrap();
        assert_eq!(after.tree_sha256, record.tree_sha256);

        // An intact tree is reported, not replaced.
        let identity = fs::metadata(&prepared).unwrap().ino();
        let again = repair_tree(&candidate, &pin, &lease).unwrap().unwrap();
        assert!(!again.repaired);
        assert!(again.retained_changed_tree.is_none());
        assert_eq!(fs::metadata(&prepared).unwrap().ino(), identity);
        drop(lease);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn repair_refuses_without_a_verified_archive_or_a_matching_extraction() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        // A tree without a preparation record was never prepared: nothing to repair.
        let unprepared = tree_fixture::prepare(&candidate, &root);
        fs::remove_file(providers(&candidate).join(unprepared.record)).unwrap();
        let first = lease(&candidate);
        assert!(
            repair_tree(&candidate, &unprepared, &first)
                .unwrap()
                .is_none()
        );
        drop(first);
        fs::remove_dir_all(&candidate.state_root).unwrap();
        fs::remove_dir_all(root.join("archive-source")).unwrap();

        let pin = tree_fixture::prepare(&candidate, &root);
        let lease = lease(&candidate);
        let prepared = providers(&candidate).join(pin.directory);
        let retained = providers(&candidate).join(pin.staging).join(pin.archive);
        tree_fixture::prune_empty_directories(&prepared);
        let changed = tree_digest(&prepared).unwrap();

        fs::write(&retained, b"not the pinned archive").unwrap();
        assert_eq!(
            repair_tree(&candidate, &pin, &lease).unwrap_err().code,
            "artifact_digest_mismatch"
        );
        fs::remove_file(&retained).unwrap();
        assert_eq!(
            repair_tree(&candidate, &pin, &lease).unwrap_err().code,
            "provider_repair_unavailable"
        );
        std::os::unix::fs::symlink(root.join("fixture-release.tar.gz"), &retained).unwrap();
        assert_eq!(
            repair_tree(&candidate, &pin, &lease).unwrap_err().code,
            "foreign_state"
        );
        fs::remove_file(&retained).unwrap();
        copy_retained_archive(&root.join("fixture-release.tar.gz"), &retained).unwrap();
        assert!(repair_staging(&candidate).is_empty());

        // A record no extraction can match keeps the changed tree and the repair staging.
        let record = providers(&candidate).join(pin.record);
        let mut recorded: Artifact = state::read(&record).unwrap();
        let original = recorded.tree_sha256.clone();
        recorded.tree_sha256 = "0".repeat(64);
        fs::remove_file(&record).unwrap();
        state::write(&record, &recorded).unwrap();
        assert_eq!(
            repair_tree(&candidate, &pin, &lease).unwrap_err().code,
            "artifact_digest_mismatch"
        );
        assert_eq!(tree_digest(&prepared).unwrap(), changed);
        assert_eq!(repair_staging(&candidate).len(), 1);

        // A record for another version is refused by name before any extraction.
        recorded.tree_sha256 = original;
        recorded.version = "1.0.1".into();
        fs::remove_file(&record).unwrap();
        state::write(&record, &recorded).unwrap();
        assert_eq!(
            repair_tree(&candidate, &pin, &lease).unwrap_err().code,
            "provider_pin_changed"
        );
        assert_eq!(repair_staging(&candidate).len(), 1);
        assert_eq!(tree_digest(&prepared).unwrap(), changed);
        drop(lease);
        fs::remove_dir_all(root).unwrap();
    }

    /// The fixture archive extracted, changed by `change` and packed again, with a pin for it
    /// that upgrades `from` in place.
    fn upgrade_fixture(
        root: &Path,
        from: &TreePin,
        name: &str,
        change: impl FnOnce(&Path),
    ) -> (PathBuf, TreePin) {
        let source = root.join(format!("{name}-source"));
        fs::create_dir(&source).unwrap();
        let tar = |arguments: &[&std::ffi::OsStr]| {
            run(
                clean_command(Path::new("/usr/bin/tar")).args(arguments),
                Duration::from_secs(60),
            )
            .unwrap();
        };
        tar(&[
            "-xzf".as_ref(),
            root.join("fixture-release.tar.gz").as_os_str(),
            "-C".as_ref(),
            source.as_os_str(),
        ]);
        change(&source.join(from.extracted));
        let archive = root.join(format!("{name}.tar.gz"));
        tar(&[
            "-czf".as_ref(),
            archive.as_os_str(),
            "-C".as_ref(),
            source.as_os_str(),
            from.extracted.as_ref(),
        ]);
        let sha256: &'static str = Box::leak(digest(&archive).unwrap().into_boxed_str());
        let upgrades_from: &'static [Predecessor] = Box::leak(Box::new([Predecessor {
            version: from.version,
            archive_sha256: from.archive_sha256,
        }]));
        let pin = TreePin {
            version: "1.0.0-hack.1",
            archive_sha256: sha256,
            upgrades_from,
            ..*from
        };
        (archive, pin)
    }

    fn upgrade_staging(candidate: &Candidate) -> Vec<String> {
        fs::read_dir(providers(candidate))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("-upgrading-") || name.contains("-previous-"))
            .collect()
    }

    #[test]
    fn a_home_on_a_predecessor_build_is_upgraded_in_place_from_the_pinned_archive() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        let old = tree_fixture::prepare(&candidate, &root);
        let (archive, pin) = upgrade_fixture(&root, &old, "rebuilt", |tree| {
            fs::write(
                tree.join("lib/libfixture.dylib"),
                b"patched fixture library",
            )
            .unwrap();
        });
        let prepared = providers(&candidate).join(pin.directory);
        // Untouched outside the provider tree: runtime state lives under run/.
        let run_state = candidate.state_root.join("run/smolvm/pool.json");
        state::private_directory(run_state.parent().unwrap()).unwrap();
        fs::write(&run_state, b"pool state").unwrap();

        assert!(upgrade_pending(&candidate, &pin).unwrap());
        assert!(!upgrade_pending(&candidate, &old).unwrap());
        // Until it is upgraded, everything that verifies the new pin names the setup remedy.
        let refusal = verify_tree(&candidate, &pin).unwrap_err();
        assert_eq!(refusal.code, "provider_pin_changed");
        assert!(
            refusal.message.contains("applies in place")
                && refusal.message.contains("runtime setup --accept-downloads")
                && !refusal.message.contains("fresh candidate home"),
            "{}",
            refusal.message
        );

        let lease = lease(&candidate);
        let upgraded = upgrade_tree(&candidate, &pin, &archive, &lease).unwrap();
        assert!(upgraded.upgraded);
        assert_eq!(upgraded.from_version, "1.0.0");
        assert_eq!(upgraded.version, "1.0.0-hack.1");
        assert!(upgraded.retained_previous_tree.is_none());
        assert_eq!(
            fs::read(prepared.join("lib/libfixture.dylib")).unwrap(),
            b"patched fixture library"
        );
        let record: Artifact = state::read(&providers(&candidate).join(pin.record)).unwrap();
        assert_eq!(record.version, pin.version);
        assert_eq!(record.archive_sha256, pin.archive_sha256);
        assert_eq!(record.tree_sha256, tree_digest(&prepared).unwrap());
        assert_eq!(upgraded.tree_sha256, record.tree_sha256);
        verify_tree(&candidate, &pin).unwrap();
        assert!(!upgrade_pending(&candidate, &pin).unwrap());
        // The previous tree and this upgrade's staging are gone; run/ is untouched.
        assert!(upgrade_staging(&candidate).is_empty());
        assert_eq!(fs::read(&run_state).unwrap(), b"pool state");
        // The retained archive is the new one, so repair works under the new pin.
        assert_eq!(
            fs::read(providers(&candidate).join(pin.staging).join(pin.archive)).unwrap(),
            fs::read(&archive).unwrap()
        );
        assert!(prepared.join("agent-rootfs/etc/periodic/daily").is_dir());
        assert!(
            !repair_tree(&candidate, &pin, &lease)
                .unwrap()
                .unwrap()
                .repaired
        );
        tree_fixture::prune_empty_directories(&prepared);
        assert!(
            repair_tree(&candidate, &pin, &lease)
                .unwrap()
                .unwrap()
                .repaired
        );
        // A second run changes nothing.
        let identity = fs::metadata(&prepared).unwrap().ino();
        let again = upgrade_tree(&candidate, &pin, &archive, &lease).unwrap();
        assert!(!again.upgraded);
        assert_eq!(fs::metadata(&prepared).unwrap().ino(), identity);
        drop(lease);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_predecessor_tree_changed_outside_hack_is_kept_aside_not_deleted() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        let old = tree_fixture::prepare(&candidate, &root);
        let (archive, pin) = upgrade_fixture(&root, &old, "rebuilt", |tree| {
            fs::write(
                tree.join("lib/libfixture.dylib"),
                b"patched fixture library",
            )
            .unwrap();
        });
        let prepared = providers(&candidate).join(pin.directory);
        fs::write(prepared.join("lib/local-notes.txt"), b"added outside Hack").unwrap();
        let lease = lease(&candidate);
        let upgraded = upgrade_tree(&candidate, &pin, &archive, &lease).unwrap();
        assert!(upgraded.upgraded);
        let kept = providers(&candidate).join(upgraded.retained_previous_tree.unwrap());
        assert_eq!(
            fs::read(kept.join("lib/local-notes.txt")).unwrap(),
            b"added outside Hack"
        );
        assert!(!prepared.join("lib/local-notes.txt").exists());
        verify_tree(&candidate, &pin).unwrap();
        drop(lease);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_interrupted_upgrade_is_finished_by_the_next_run() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        let old = tree_fixture::prepare(&candidate, &root);
        let (archive, pin) = upgrade_fixture(&root, &old, "rebuilt", |tree| {
            fs::write(
                tree.join("lib/libfixture.dylib"),
                b"patched fixture library",
            )
            .unwrap();
        });
        let prepared = providers(&candidate).join(pin.directory);
        // Interrupted after the prepared tree was renamed aside: no tree, old record.
        fs::rename(&prepared, root.join("moved-aside")).unwrap();
        let lease = lease(&candidate);
        assert!(
            upgrade_tree(&candidate, &pin, &archive, &lease)
                .unwrap()
                .upgraded
        );
        verify_tree(&candidate, &pin).unwrap();
        // Interrupted after the fresh tree was in place but before the record: retried.
        let record_path = providers(&candidate).join(pin.record);
        let mut record: Artifact = state::read(&record_path).unwrap();
        record.version = old.version.into();
        record.archive_sha256 = old.archive_sha256.into();
        state::write(&record_path, &record).unwrap();
        assert!(upgrade_pending(&candidate, &pin).unwrap());
        assert!(
            upgrade_tree(&candidate, &pin, &archive, &lease)
                .unwrap()
                .upgraded
        );
        verify_tree(&candidate, &pin).unwrap();
        assert!(upgrade_staging(&candidate).is_empty());
        drop(lease);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_upgrade_refuses_changed_guest_inputs_other_pins_and_wrong_archives() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        let old = tree_fixture::prepare(&candidate, &root);
        let prepared = providers(&candidate).join(old.directory);
        let record_path = providers(&candidate).join(old.record);
        let before = (
            fs::read(&record_path).unwrap(),
            tree_digest(&prepared).unwrap(),
        );
        let unchanged = |candidate: &Candidate| {
            assert_eq!(
                (
                    fs::read(&record_path).unwrap(),
                    tree_digest(&prepared).unwrap()
                ),
                before
            );
            assert!(
                upgrade_staging(candidate)
                    .iter()
                    .all(|name| name.contains("-upgrading-"))
            );
        };
        let lease = lease(&candidate);
        // A guest root filesystem change is not a host-library rebuild.
        let (archive, pin) = upgrade_fixture(&root, &old, "rootfs", |tree| {
            fs::write(tree.join("agent-rootfs/etc/hostname"), b"changed").unwrap();
        });
        let error = upgrade_tree(&candidate, &pin, &archive, &lease).unwrap_err();
        assert_eq!(error.code, "provider_upgrade_incompatible");
        assert!(error.message.contains("agent root filesystem"));
        unchanged(&candidate);
        // Nor is a disk template change.
        let (archive, pin) = upgrade_fixture(&root, &old, "template", |tree| {
            fs::write(tree.join("storage-template.ext4.zst"), b"template").unwrap();
        });
        let error = upgrade_tree(&candidate, &pin, &archive, &lease).unwrap_err();
        assert_eq!(error.code, "provider_upgrade_incompatible");
        assert!(error.message.contains("storage-template.ext4.zst"));
        unchanged(&candidate);
        // The archive must be the pinned one.
        let (_, pin) = upgrade_fixture(&root, &old, "rebuilt", |tree| {
            fs::write(tree.join("lib/libfixture.dylib"), b"patched").unwrap();
        });
        let error = upgrade_tree(
            &candidate,
            &pin,
            &root.join("fixture-release.tar.gz"),
            &lease,
        )
        .unwrap_err();
        assert_eq!(error.code, "artifact_digest_mismatch");
        unchanged(&candidate);
        // A home on any other pin keeps the fresh-home refusal.
        let other = TreePin {
            upgrades_from: &[],
            ..pin
        };
        assert!(!upgrade_pending(&candidate, &other).unwrap());
        let error =
            upgrade_tree(&candidate, &other, &root.join("rebuilt.tar.gz"), &lease).unwrap_err();
        assert_eq!(error.code, "provider_pin_changed");
        assert!(error.message.contains("fresh candidate home"));
        unchanged(&candidate);
        drop(lease);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn published_pin_manifest_matches_the_executor() {
        let pins: serde_json::Value =
            serde_json::from_str(include_str!("../../provider-pins.json")).unwrap();
        assert_eq!(pins["docker"]["version"], ENGINE_VERSION);
        assert_eq!(pins["docker"]["archive_sha256"], ENGINE_SHA256);
        const PLATFORM: &str = "darwin-arm64";
        assert_eq!(pins["buildx"]["version"], BUILDER_VERSION);
        assert_eq!(pins["buildx"]["platform"], PLATFORM);
        assert_eq!(pins["buildx"]["archive_sha256"], BUILDER_SHA256);
        assert_eq!(
            pins["buildx"]["url"],
            format!(
                "https://github.com/docker/buildx/releases/download/v{BUILDER_VERSION}/buildx-v{BUILDER_VERSION}.{PLATFORM}"
            )
        );
        assert_eq!(
            BUILDER.directory,
            format!("buildx-{BUILDER_VERSION}-{PLATFORM}")
        );
        assert_eq!(BUILDER.version, BUILDER_VERSION);
        assert_eq!(BUILDER.sha256, BUILDER_SHA256);
    }
    fn test_pin(bytes: &[u8]) -> BinaryPin {
        test_binary_pin(bytes)
    }
    #[test]
    fn a_home_without_the_builder_is_refused_by_name_with_the_setup_remedy() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        // A brand-new home, then one whose provider set was set up without a builder.
        for prepared_providers in [false, true] {
            if prepared_providers {
                state::private_directory(&providers(&candidate)).unwrap();
            }
            let error = verify_builder(&candidate).unwrap_err();
            assert_eq!(error.code, "builder_not_prepared");
            assert_eq!(error.code, BUILDER_NOT_PREPARED);
            // Fixed text reaches the user as written; the missing file's OS error never does.
            assert!(error.message_fixed);
            assert_eq!(error.message, BUILDER_NOT_PREPARED_MESSAGE);
            assert!(!error.message.contains("os error"));
            assert_eq!(
                builder_state(&candidate).unwrap(),
                BuilderState::NotPrepared
            );
            // The preflight reports the same home as lacking the builder, not as failed.
            assert!(!builder_prepared(&candidate).unwrap());
        }
        for text in [
            "image builder is not installed in this native home",
            "hack native setup --accept-downloads",
            "--builder <pinned builder file>",
            "runtime prepare-builder --archive <pinned builder file>",
        ] {
            assert!(BUILDER_NOT_PREPARED_MESSAGE.contains(text), "{text}");
        }
        // The frontend keeps a fixed message only as one printable line of at most 400
        // characters, and a build failure line is cut at 512.
        assert!(BUILDER_NOT_PREPARED_MESSAGE.len() <= 400);
        assert!(
            BUILDER_NOT_PREPARED_MESSAGE
                .bytes()
                .all(|byte| (0x20..=0x7e).contains(&byte))
        );
        // Looking created nothing.
        assert!(!candidate.state_root.join("run").exists());
        assert!(!candidate.state_root.join("setup").exists());
        assert_eq!(fs::read_dir(providers(&candidate)).unwrap().count(), 0);

        // A builder that is there but is not the recorded bytes keeps its own refusal,
        // in the build and in the preflight; only its record-level state calls it prepared.
        recorded_builder_fixture(&candidate);
        assert_eq!(builder_state(&candidate).unwrap(), BuilderState::Prepared);
        for error in [
            verify_builder(&candidate).unwrap_err(),
            builder_prepared(&candidate).unwrap_err(),
        ] {
            assert_eq!(error.code, "artifact_digest_mismatch");
            assert!(error.message.contains("prepared tree changed"));
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn a_half_prepared_binary_is_not_prepared_and_preparing_again_finishes_it() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        let bytes = b"#!/bin/sh\nexit 0\n";
        let pin = test_pin(bytes);
        let source = root.join("release-asset");
        fs::write(&source, bytes).unwrap();
        let prepared = prepare_binary(&candidate, &source, &pin).unwrap();
        let record = providers(&candidate).join(pin.record);
        let tree = binary_root(&candidate, &pin);
        let executable = tree.join(pin.executable);
        let not_prepared = |candidate: &Candidate| {
            let error = verify_binary(candidate, &pin).unwrap_err();
            assert_eq!(error.code, BUILDER_NOT_PREPARED);
            assert_eq!(error.message, pin.not_prepared);
            assert!(error.message_fixed);
            assert_eq!(
                binary_state(candidate, &pin).unwrap(),
                BuilderState::NotPrepared
            );
        };

        // A record without its directory: preparing again installs the directory.
        fs::rename(&tree, root.join("moved-aside")).unwrap();
        not_prepared(&candidate);
        let again = prepare_binary(&candidate, &source, &pin).unwrap();
        assert_eq!(again.tree_sha256, prepared.tree_sha256);
        verify_binary(&candidate, &pin).unwrap();
        assert_eq!(
            binary_state(&candidate, &pin).unwrap(),
            BuilderState::Prepared
        );

        // A directory without its record, as a preparation interrupted between publishing
        // the directory and writing the record leaves it: preparing again writes the record
        // for the unchanged directory and replaces nothing.
        fs::remove_file(&record).unwrap();
        fs::create_dir(providers(&candidate).join(pin.staging)).unwrap();
        let identity = fs::metadata(&executable).unwrap().ino();
        not_prepared(&candidate);
        let finished = prepare_binary(&candidate, &source, &pin).unwrap();
        assert_eq!(finished.tree_sha256, prepared.tree_sha256);
        assert_eq!(fs::metadata(&executable).unwrap().ino(), identity);
        assert!(!providers(&candidate).join(pin.staging).exists());
        verify_binary(&candidate, &pin).unwrap();

        // A directory without a record that is not exactly the pinned executable is
        // refused as changed. It gets no record and is not repaired.
        let refused = |change: &str| {
            let error = prepare_binary(&candidate, &source, &pin).unwrap_err();
            assert_eq!(error.code, "artifact_digest_mismatch", "{change}");
            assert!(!record.exists(), "{change}");
            // A build says the same, so nothing names a remedy that would refuse.
            assert_eq!(
                verify_binary(&candidate, &pin).unwrap_err().code,
                "artifact_digest_mismatch",
                "{change}"
            );
        };
        fs::remove_file(&record).unwrap();
        fs::write(tree.join("plugin"), b"extra").unwrap();
        refused("an extra file");
        fs::remove_file(tree.join("plugin")).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        refused("a wider mode");
        fs::write(&executable, b"#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        refused("other bytes");
        fs::remove_file(&executable).unwrap();
        refused("an empty directory");

        // With its record, a directory that lost its executable is changed, not absent.
        fs::write(&executable, bytes).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        prepare_binary(&candidate, &source, &pin).unwrap();
        fs::remove_file(&executable).unwrap();
        assert_eq!(
            verify_binary(&candidate, &pin).unwrap_err().code,
            "artifact_digest_mismatch"
        );
        assert_eq!(
            binary_state(&candidate, &pin).unwrap(),
            BuilderState::Changed
        );
        fs::remove_dir_all(root).unwrap();
    }
    /// A prepared test client, then its record removed: the state an interrupted
    /// preparation leaves between publishing the directory and writing the record.
    struct Unrecorded {
        root: PathBuf,
        candidate: Candidate,
        pin: BinaryPin,
        source: PathBuf,
        record: PathBuf,
        tree: PathBuf,
        executable: PathBuf,
    }
    const CLIENT: &[u8] = b"#!/bin/sh\nexit 0\n";
    const OTHER_CLIENT: &[u8] = b"#!/bin/sh\nexit 1\n";
    fn unrecorded() -> Unrecorded {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        let pin = test_pin(CLIENT);
        let source = root.join("release-asset");
        fs::write(&source, CLIENT).unwrap();
        prepare_binary(&candidate, &source, &pin).unwrap();
        let record = providers(&candidate).join(pin.record);
        let tree = binary_root(&candidate, &pin);
        let executable = tree.join(pin.executable);
        fs::remove_file(&record).unwrap();
        Unrecorded {
            root,
            candidate,
            pin,
            source,
            record,
            tree,
            executable,
        }
    }
    #[test]
    fn the_pinned_tree_digest_is_the_digest_of_a_prepared_tree() {
        for bytes in [CLIENT, OTHER_CLIENT, b"x".as_slice()] {
            let root = fixture();
            let candidate = Candidate::discover(&root).unwrap();
            let pin = test_pin(bytes);
            let source = root.join("release-asset");
            fs::write(&source, bytes).unwrap();
            let prepared = prepare_binary(&candidate, &source, &pin).unwrap();
            // Computed from the pin alone, and equal to what hashing the tree gives.
            assert_eq!(prepared.tree_sha256, pinned_tree_digest(&pin));
            assert_eq!(
                tree_digest(&binary_root(&candidate, &pin)).unwrap(),
                pinned_tree_digest(&pin)
            );
            let recorded: Artifact = state::read(&providers(&candidate).join(pin.record)).unwrap();
            assert_eq!(recorded.tree_sha256, pinned_tree_digest(&pin));
            fs::remove_dir_all(root).unwrap();
        }
        assert_ne!(
            pinned_tree_digest(&test_pin(CLIENT)),
            pinned_tree_digest(&test_pin(OTHER_CLIENT))
        );
    }
    #[test]
    fn an_executable_replaced_between_the_pin_check_and_the_record_is_refused() {
        let home = unrecorded();
        let pinned = pinned_tree_digest(&home.pin);
        // Another process replaces the executable after it was checked against the pin
        // and before the record is written: the window the record must not bless.
        let target = home.executable.clone();
        BEFORE_RECORD.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                fs::write(&target, OTHER_CLIENT).unwrap();
                fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
            }));
        });
        let error = prepare_binary(&home.candidate, &home.source, &home.pin).unwrap_err();
        assert!(
            BEFORE_RECORD.with(|hook| hook.borrow().is_none()),
            "the replacement window was not reached"
        );
        assert_eq!(error.code, "artifact_digest_mismatch");
        assert_eq!(fs::read(&home.executable).unwrap(), OTHER_CLIENT);
        // The record that was written describes the pinned tree, not the replacement.
        let written: Artifact = state::read(&home.record).unwrap();
        assert_eq!(written.tree_sha256, pinned);
        assert_ne!(written.tree_sha256, tree_digest(&home.tree).unwrap());
        // So the replacement is refused by every later verification and preparation,
        // and it is never repaired.
        assert_eq!(
            verify_binary(&home.candidate, &home.pin).unwrap_err().code,
            "artifact_digest_mismatch"
        );
        assert_eq!(
            prepare_binary(&home.candidate, &home.source, &home.pin)
                .unwrap_err()
                .code,
            "artifact_digest_mismatch"
        );
        assert_eq!(fs::read(&home.executable).unwrap(), OTHER_CLIENT);
        // The same record accepts the pinned bytes again.
        fs::write(&home.executable, CLIENT).unwrap();
        verify_binary(&home.candidate, &home.pin).unwrap();
        fs::remove_dir_all(&home.root).unwrap();
    }
    #[test]
    fn an_unrecorded_directory_is_adopted_only_with_the_metadata_preparation_publishes() {
        let home = unrecorded();
        // The pinned executable alone, in a directory other users can enter or write.
        for mode in [0o777, 0o755, 0o750, 0o710] {
            fs::set_permissions(&home.tree, fs::Permissions::from_mode(mode)).unwrap();
            for error in [
                prepare_binary(&home.candidate, &home.source, &home.pin).unwrap_err(),
                verify_binary(&home.candidate, &home.pin).unwrap_err(),
            ] {
                assert_eq!(error.code, "artifact_digest_mismatch", "{mode:o}");
            }
            assert!(!home.record.exists(), "{mode:o}");
            // Refused as it is: its permissions are never changed.
            assert_eq!(
                fs::metadata(&home.tree).unwrap().mode() & 0o7777,
                mode,
                "{mode:o}"
            );
        }
        fs::set_permissions(&home.tree, fs::Permissions::from_mode(0o700)).unwrap();
        prepare_binary(&home.candidate, &home.source, &home.pin).unwrap();
        verify_binary(&home.candidate, &home.pin).unwrap();

        // Another owner and a non-directory cannot be made on disk by a test.
        // SAFETY: geteuid has no preconditions.
        let user = unsafe { libc::geteuid() };
        assert!(published_directory(true, user, 0o040_700, user));
        assert!(!published_directory(true, user + 1, 0o040_700, user));
        assert!(!published_directory(true, 0, 0o040_700, user + 1));
        assert!(!published_directory(false, user, 0o100_700, user));
        assert!(!published_directory(true, user, 0o040_777, user));
        assert!(!published_directory(true, user, 0o041_700, user));
        fs::remove_dir_all(&home.root).unwrap();
    }
    #[test]
    fn an_interrupted_record_write_is_cleared_and_a_foreign_pending_entry_is_refused() {
        let home = unrecorded();
        let pending = home.record.with_extension("pending");
        let leave_pending = |bytes: &[u8]| {
            // As `state::write` leaves it when a run stops between creating its
            // temporary and renaming it over the record.
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&pending)
                .unwrap();
            std::io::Write::write_all(&mut file, bytes).unwrap();
        };
        let prepare = || prepare_binary(&home.candidate, &home.source, &home.pin);

        // The directory is published and the record write was interrupted.
        leave_pending(b"{\"version\": \"1.2");
        assert_eq!(
            verify_binary(&home.candidate, &home.pin).unwrap_err().code,
            BUILDER_NOT_PREPARED
        );
        let finished = prepare().unwrap();
        assert_eq!(finished.tree_sha256, pinned_tree_digest(&home.pin));
        assert!(!pending.exists());
        verify_binary(&home.candidate, &home.pin).unwrap();

        // The same leftover with nothing else prepared: a new preparation completes.
        fs::remove_file(&home.record).unwrap();
        fs::remove_file(&home.executable).unwrap();
        fs::remove_dir(&home.tree).unwrap();
        leave_pending(b"");
        prepare().unwrap();
        assert!(!pending.exists());
        verify_binary(&home.candidate, &home.pin).unwrap();

        // Anything that is not our private temporary is left in place and refuses
        // preparation: a symlink is neither followed nor removed.
        fs::remove_file(&home.record).unwrap();
        let elsewhere = home.root.join("elsewhere");
        fs::write(&elsewhere, b"keep").unwrap();
        std::os::unix::fs::symlink(&elsewhere, &pending).unwrap();
        assert_eq!(prepare().unwrap_err().code, "foreign_state");
        assert!(
            fs::symlink_metadata(&pending)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read(&elsewhere).unwrap(), b"keep");
        assert!(!home.record.exists());
        fs::remove_file(&pending).unwrap();

        fs::create_dir(&pending).unwrap();
        assert_eq!(prepare().unwrap_err().code, "foreign_state");
        assert!(pending.is_dir());
        fs::remove_dir(&pending).unwrap();

        leave_pending(b"partial");
        fs::set_permissions(&pending, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(prepare().unwrap_err().code, "foreign_state");
        fs::set_permissions(&pending, fs::Permissions::from_mode(0o600)).unwrap();
        let second = home.root.join("second-link");
        fs::hard_link(&pending, &second).unwrap();
        assert_eq!(prepare().unwrap_err().code, "foreign_state");
        assert_eq!(fs::read(&pending).unwrap(), b"partial");
        assert!(!home.record.exists());

        // Once it is our private temporary again, preparation clears it and completes.
        fs::remove_file(&second).unwrap();
        prepare().unwrap();
        assert!(!pending.exists());
        verify_binary(&home.candidate, &home.pin).unwrap();
        fs::remove_dir_all(&home.root).unwrap();
    }
    #[test]
    fn a_builder_binary_that_misses_the_pin_creates_no_state() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        let untrusted = root.join("untrusted-client");
        fs::write(&untrusted, b"not the pinned client").unwrap();
        let error = prepare_binary(&candidate, &untrusted, &BUILDER).unwrap_err();
        assert_eq!(error.code, "artifact_digest_mismatch");
        let directory = root.join("not-a-file");
        fs::create_dir(&directory).unwrap();
        let error = prepare_binary(&candidate, &directory, &BUILDER).unwrap_err();
        assert_eq!(error.code, "artifact_digest_mismatch");
        assert!(!candidate.state_root.exists());
        assert_eq!(
            verify_builder(&candidate).unwrap_err().code,
            BUILDER_NOT_PREPARED
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn a_prepared_pinned_binary_is_reused_and_any_tree_change_refuses_execution() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        let bytes = b"#!/bin/sh\nexit 0\n";
        let pin = test_pin(bytes);
        let source = root.join("release-asset");
        fs::write(&source, bytes).unwrap();
        let prepared = prepare_binary(&candidate, &source, &pin).unwrap();
        assert_eq!(prepared.version, "1.2.3");
        assert_eq!(prepared.archive_sha256, pin.sha256);
        let executable = binary_root(&candidate, &pin).join(pin.executable);
        let metadata = fs::symlink_metadata(&executable).unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o700);
        assert_eq!(fs::read(&executable).unwrap(), bytes);
        // The caller's file is copied, never moved or linked.
        assert_eq!(fs::read(&source).unwrap(), bytes);
        assert_ne!(metadata.ino(), fs::metadata(&source).unwrap().ino());
        assert!(
            !candidate
                .state_root
                .join("providers")
                .join(pin.staging)
                .exists()
        );
        // Preparing again verifies and reuses the existing tree.
        let again = prepare_binary(&candidate, &source, &pin).unwrap();
        assert_eq!(again.tree_sha256, prepared.tree_sha256);
        assert_eq!(
            verify_binary(&candidate, &pin).unwrap().tree_sha256,
            prepared.tree_sha256
        );

        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let error = verify_binary(&candidate, &pin).unwrap_err();
        assert_eq!(error.code, "artifact_digest_mismatch");
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        verify_binary(&candidate, &pin).unwrap();

        fs::write(&executable, b"#!/bin/sh\nexit 1\n").unwrap();
        assert_eq!(
            verify_binary(&candidate, &pin).unwrap_err().code,
            "artifact_digest_mismatch"
        );
        // A changed tree is never repaired by a later prepare.
        assert_eq!(
            prepare_binary(&candidate, &source, &pin).unwrap_err().code,
            "artifact_digest_mismatch"
        );
        fs::write(&executable, bytes).unwrap();
        verify_binary(&candidate, &pin).unwrap();

        let extra = binary_root(&candidate, &pin).join("plugin");
        fs::write(&extra, b"extra").unwrap();
        assert!(verify_binary(&candidate, &pin).is_err());
        fs::remove_file(&extra).unwrap();

        let other_version = BinaryPin {
            version: "1.2.4",
            ..test_pin(bytes)
        };
        assert_eq!(
            verify_binary(&candidate, &other_version).unwrap_err().code,
            "artifact_digest_mismatch"
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn a_replaced_prepared_executable_or_aliased_root_refuses() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        let bytes = b"pinned client";
        let pin = test_pin(bytes);
        let source = root.join("release-asset");
        fs::write(&source, bytes).unwrap();
        prepare_binary(&candidate, &source, &pin).unwrap();
        let prepared = binary_root(&candidate, &pin);
        let executable = prepared.join(pin.executable);
        fs::remove_file(&executable).unwrap();
        std::os::unix::fs::symlink(&source, &executable).unwrap();
        assert!(verify_binary(&candidate, &pin).is_err());
        fs::remove_file(&executable).unwrap();
        fs::write(&executable, bytes).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        verify_binary(&candidate, &pin).unwrap();

        let moved = root.join("moved");
        fs::rename(&prepared, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &prepared).unwrap();
        assert_eq!(
            verify_binary(&candidate, &pin).unwrap_err().code,
            "aliased_state"
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn an_interrupted_preparation_is_retained_and_refused() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        let bytes = b"pinned client";
        let pin = test_pin(bytes);
        let source = root.join("release-asset");
        fs::write(&source, bytes).unwrap();
        let leftover = candidate
            .state_root
            .join("providers")
            .join(pin.staging)
            .join(pin.directory);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&leftover)
            .unwrap();
        fs::write(leftover.join(pin.executable), b"partial").unwrap();
        assert!(prepare_binary(&candidate, &source, &pin).is_err());
        assert_eq!(fs::read(leftover.join(pin.executable)).unwrap(), b"partial");
        assert!(!binary_root(&candidate, &pin).exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn unexpected_large_sparse_files_are_rejected_before_hashing_gigabytes() {
        let root = fixture();
        let path = root.join("unexpected-template.ext4");
        File::create(&path)
            .unwrap()
            .set_len(20 * 1024 * 1024 * 1024)
            .unwrap();
        let started = std::time::Instant::now();
        assert_eq!(digest(&path).unwrap_err().code, "artifact_invalid");
        assert!(started.elapsed() < Duration::from_secs(1));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn only_the_owned_regular_ready_marker_is_excluded_from_guest_base_verification() {
        let root = fixture();
        fs::write(root.join("agent"), b"trusted").unwrap();
        let baseline = rootfs_digest(&root, None).unwrap();
        let marker = root.join(".vmm-ready.owned");
        fs::write(&marker, b"ready").unwrap();
        assert_eq!(
            rootfs_digest(&root, Some(".vmm-ready.owned")).unwrap(),
            baseline
        );
        fs::write(root.join("agent"), b"changed").unwrap();
        assert_ne!(
            rootfs_digest(&root, Some(".vmm-ready.owned")).unwrap(),
            baseline
        );
        fs::remove_file(&marker).unwrap();
        std::os::unix::fs::symlink("/must-not-follow", &marker).unwrap();
        assert!(rootfs_digest(&root, Some(".vmm-ready.owned")).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn resolve_agent_rootfs_finds_prepared_or_sibling_and_refuses_symlinks_or_missing() {
        let root = fixture();
        let mut candidate = Candidate::discover(&root).unwrap();
        let bundle = root.join("bundle");
        fs::create_dir_all(&bundle).unwrap();
        candidate.executable = bundle.join("hack-runtime");
        fs::write(&candidate.executable, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&candidate.executable, fs::Permissions::from_mode(0o700)).unwrap();

        // Missing everywhere -> fails closed with hack_vmm_agent_rootfs_missing.
        let missing = resolve_agent_rootfs(&candidate).unwrap_err();
        assert_eq!(missing.code, "hack_vmm_agent_rootfs_missing");

        // Sibling beside resolved hack-vmm binary is accepted.
        let vmm = bundle.join("hack-vmm");
        fs::write(&vmm, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&vmm, fs::Permissions::from_mode(0o700)).unwrap();
        let sibling_rootfs = bundle.join("agent-rootfs");
        fs::create_dir_all(&sibling_rootfs).unwrap();
        assert_eq!(resolve_agent_rootfs(&candidate).unwrap(), sibling_rootfs);

        // Prepared providers/hack-vmm/agent-rootfs takes precedence over sibling.
        let prepared_rootfs = vmm_root(&candidate).join("agent-rootfs");
        fs::create_dir_all(&prepared_rootfs).unwrap();
        assert_eq!(resolve_agent_rootfs(&candidate).unwrap(), prepared_rootfs);

        // Symlink at providers/hack-vmm/agent-rootfs is refused with artifact_invalid.
        fs::remove_dir_all(&prepared_rootfs).unwrap();
        std::os::unix::fs::symlink(&sibling_rootfs, &prepared_rootfs).unwrap();
        let symlink_err = resolve_agent_rootfs(&candidate).unwrap_err();
        assert_eq!(symlink_err.code, "artifact_invalid");

        // Retained legacy providers/smolvm-1.35.4-darwin-arm64/agent-rootfs is accepted when
        // neither prepared hack-vmm nor bundle sibling exist.
        fs::remove_file(&prepared_rootfs).unwrap();
        fs::remove_dir_all(&sibling_rootfs).unwrap();
        let legacy_rootfs = legacy_smolvm_root(&candidate).join("agent-rootfs");
        fs::create_dir_all(&legacy_rootfs).unwrap();
        assert_eq!(resolve_agent_rootfs(&candidate).unwrap(), legacy_rootfs);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolve_guest_template_checks_prepared_sibling_and_legacy_and_refuses_symlinks() {
        let root = fixture();
        let mut candidate = Candidate::discover(&root).unwrap();
        let bundle = root.join("bundle");
        fs::create_dir_all(&bundle).unwrap();
        candidate.executable = bundle.join("hack-runtime");
        fs::write(&candidate.executable, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&candidate.executable, fs::Permissions::from_mode(0o700)).unwrap();
        let vmm = bundle.join("hack-vmm");
        fs::write(&vmm, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&vmm, fs::Permissions::from_mode(0o700)).unwrap();

        assert_eq!(
            resolve_guest_template(&candidate, "storage-template.ext4.zst").unwrap(),
            None
        );

        let legacy_tpl = legacy_smolvm_root(&candidate).join("storage-template.ext4.zst");
        fs::create_dir_all(legacy_tpl.parent().unwrap()).unwrap();
        fs::write(&legacy_tpl, b"legacy").unwrap();
        assert_eq!(
            resolve_guest_template(&candidate, "storage-template.ext4.zst").unwrap(),
            Some(legacy_tpl.clone())
        );

        let sibling_tpl = bundle.join("storage-template.ext4.zst");
        fs::write(&sibling_tpl, b"sibling").unwrap();
        assert_eq!(
            resolve_guest_template(&candidate, "storage-template.ext4.zst").unwrap(),
            Some(sibling_tpl.clone())
        );

        let prepared_tpl = vmm_root(&candidate).join("storage-template.ext4.zst");
        fs::create_dir_all(prepared_tpl.parent().unwrap()).unwrap();
        fs::write(&prepared_tpl, b"prepared").unwrap();
        assert_eq!(
            resolve_guest_template(&candidate, "storage-template.ext4.zst").unwrap(),
            Some(prepared_tpl.clone())
        );

        fs::remove_file(&prepared_tpl).unwrap();
        std::os::unix::fs::symlink(&sibling_tpl, &prepared_tpl).unwrap();
        let err = resolve_guest_template(&candidate, "storage-template.ext4.zst").unwrap_err();
        assert_eq!(err.code, "artifact_invalid");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn verify_for_stop_accepts_running_legacy_smolvm_bin_without_hack_vmm() {
        let root = fixture();
        let mut candidate = Candidate::discover(&root).unwrap();
        let empty_bin = root.join("empty-bin");
        fs::create_dir_all(&empty_bin).unwrap();
        candidate.executable = empty_bin.join("hack-runtime");
        fs::write(&candidate.executable, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&candidate.executable, fs::Permissions::from_mode(0o700)).unwrap();

        let legacy_bin = legacy_smolvm_root(&candidate).join("smolvm-bin");
        fs::create_dir_all(legacy_bin.parent().unwrap()).unwrap();
        fs::write(&legacy_bin, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&legacy_bin, fs::Permissions::from_mode(0o700)).unwrap();
        let fixture_sha = digest(&legacy_bin).unwrap();

        let legacy_owner: state::Owner = serde_json::from_value(serde_json::json!({
            "version": 1, "checkout": "/fixture", "token": "fixture", "machine": "fixture",
            "short_home": "/fixture", "created": true, "phase": "running",
            "process": {
                "pid": 12345,
                "start_micros": 1_000_000,
                "uid": unsafe { libc::geteuid() },
                "executable": legacy_bin
            },
            "storage": null, "overlay": null, "guest_boot_id": null,
            "daemon_pid": null, "daemon_start": null, "rootfs_digest": null
        }))
        .unwrap();

        // Even with no hack-vmm binary anywhere, stopping a verified legacy 1.35.4 smolvm-bin passes.
        let verified =
            verify_for_stop_with_legacy_digest(&candidate, &legacy_owner, &fixture_sha).unwrap();
        assert_eq!(verified.version, LEGACY_SMOLVM_DIR);

        // Tampered smolvm-bin digest at the pinned legacy path is refused.
        assert_eq!(
            verify_for_stop(&candidate, &legacy_owner).unwrap_err().code,
            "artifact_digest_mismatch"
        );

        // Non-executable legacy binary is refused.
        fs::set_permissions(&legacy_bin, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            verify_for_stop_with_legacy_digest(&candidate, &legacy_owner, &fixture_sha)
                .unwrap_err()
                .code,
            "artifact_invalid"
        );

        // Symlink legacy binary is refused.
        let target = root.join("other-bin");
        fs::write(&target, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_file(&legacy_bin).unwrap();
        std::os::unix::fs::symlink(&target, &legacy_bin).unwrap();
        assert!(
            verify_for_stop_with_legacy_digest(&candidate, &legacy_owner, &fixture_sha).is_err()
        );

        // Another directory under providers/ is NOT accepted as legacy smolvm-1.35.4-darwin-arm64.
        let other_provider_bin = candidate
            .state_root
            .join("providers/other-provider/smolvm-bin");
        fs::create_dir_all(other_provider_bin.parent().unwrap()).unwrap();
        fs::write(&other_provider_bin, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&other_provider_bin, fs::Permissions::from_mode(0o700)).unwrap();
        let other_provider_owner: state::Owner = serde_json::from_value(serde_json::json!({
            "version": 1, "checkout": "/fixture", "token": "fixture", "machine": "fixture",
            "short_home": "/fixture", "created": true, "phase": "running",
            "process": {
                "pid": 12345,
                "start_micros": 1_000_000,
                "uid": unsafe { libc::geteuid() },
                "executable": other_provider_bin
            },
            "storage": null, "overlay": null, "guest_boot_id": null,
            "daemon_pid": null, "daemon_start": null, "rootfs_digest": null
        }))
        .unwrap();
        assert_eq!(
            verify_for_stop_with_legacy_digest(&candidate, &other_provider_owner, &fixture_sha)
                .unwrap_err()
                .code,
            "hack_vmm_unavailable"
        );

        // Ambient smolvm-bin outside providers/ is never treated as a legacy owner and falls
        // through to hack-vmm verification (which fails when hack-vmm is absent).
        let ambient_owner: state::Owner = serde_json::from_value(serde_json::json!({
            "version": 1, "checkout": "/fixture", "token": "fixture", "machine": "fixture",
            "short_home": "/fixture", "created": true, "phase": "running",
            "process": {
                "pid": 12345,
                "start_micros": 1_000_000,
                "uid": unsafe { libc::geteuid() },
                "executable": "/tmp/untrusted/smolvm-bin"
            },
            "storage": null, "overlay": null, "guest_boot_id": null,
            "daemon_pid": null, "daemon_start": null, "rootfs_digest": null
        }))
        .unwrap();
        assert_eq!(
            verify_for_stop(&candidate, &ambient_owner)
                .unwrap_err()
                .code,
            "hack_vmm_unavailable"
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolve_guest_template_finds_prepared_or_sibling_and_refuses_symlinks() {
        let root = fixture();
        let mut candidate = Candidate::discover(&root).unwrap();
        let bundle = root.join("bundle");
        fs::create_dir_all(&bundle).unwrap();
        candidate.executable = bundle.join("hack-runtime");
        fs::write(&candidate.executable, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&candidate.executable, fs::Permissions::from_mode(0o700)).unwrap();

        // Missing everywhere returns Ok(None) so template-free boot stays supported.
        assert_eq!(
            resolve_guest_template(&candidate, "storage-template.ext4.zst").unwrap(),
            None
        );

        // Sibling beside resolved hack-vmm binary is accepted.
        let vmm = bundle.join("hack-vmm");
        fs::write(&vmm, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&vmm, fs::Permissions::from_mode(0o700)).unwrap();
        let sibling = bundle.join("storage-template.ext4.zst");
        fs::write(&sibling, b"zst-bytes").unwrap();
        assert_eq!(
            resolve_guest_template(&candidate, "storage-template.ext4.zst").unwrap(),
            Some(sibling.clone())
        );

        // Prepared providers/hack-vmm/<name> takes precedence over sibling.
        let prepared_dir = vmm_root(&candidate);
        fs::create_dir_all(&prepared_dir).unwrap();
        let prepared = prepared_dir.join("storage-template.ext4.zst");
        fs::write(&prepared, b"prepared-zst-bytes").unwrap();
        assert_eq!(
            resolve_guest_template(&candidate, "storage-template.ext4.zst").unwrap(),
            Some(prepared.clone())
        );

        // Symlink at providers/hack-vmm/<name> is refused with artifact_invalid.
        fs::remove_file(&prepared).unwrap();
        std::os::unix::fs::symlink(&sibling, &prepared).unwrap();
        let err = resolve_guest_template(&candidate, "storage-template.ext4.zst").unwrap_err();
        assert_eq!(err.code, "artifact_invalid");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ensure_agent_rootfs_extracts_flat_tarball_atomically_and_refreshes_on_change() {
        let root = fixture();
        let mut candidate = Candidate::discover(&root).unwrap();
        let bundle = root.join("bundle");
        fs::create_dir_all(&bundle).unwrap();
        candidate.executable = bundle.join("hack-runtime");
        fs::write(&candidate.executable, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&candidate.executable, fs::Permissions::from_mode(0o700)).unwrap();
        let vmm = bundle.join("hack-vmm");
        fs::write(&vmm, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&vmm, fs::Permissions::from_mode(0o700)).unwrap();

        let write_tarball = |path: &Path, busybox_bytes: &[u8]| {
            let file = File::create(path).unwrap();
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut builder = tar::Builder::new(encoder);

            for (dir, mode) in [
                ("agent-rootfs", 0o755u32),
                ("agent-rootfs/bin", 0o755u32),
                ("agent-rootfs/var", 0o755u32),
                ("agent-rootfs/var/empty", 0o500u32),
            ] {
                let mut hdr = tar::Header::new_gnu();
                hdr.set_entry_type(tar::EntryType::Directory);
                hdr.set_size(0);
                hdr.set_mode(mode);
                hdr.set_cksum();
                builder
                    .append_data(&mut hdr, dir, std::io::empty())
                    .unwrap();
            }

            let mut file_hdr = tar::Header::new_gnu();
            file_hdr.set_entry_type(tar::EntryType::Regular);
            file_hdr.set_size(busybox_bytes.len() as u64);
            file_hdr.set_mode(0o755);
            file_hdr.set_cksum();
            builder
                .append_data(&mut file_hdr, "agent-rootfs/bin/busybox", busybox_bytes)
                .unwrap();

            let mut link_hdr = tar::Header::new_gnu();
            link_hdr.set_entry_type(tar::EntryType::Symlink);
            link_hdr.set_size(0);
            link_hdr.set_mode(0o777);
            link_hdr.set_cksum();
            builder
                .append_link(&mut link_hdr, "agent-rootfs/bin/sh", "/bin/busybox")
                .unwrap();

            let encoder = builder.into_inner().unwrap();
            encoder.finish().unwrap();
        };

        let archive = bundle.join(AGENT_ROOTFS_ARCHIVE_NAME);
        write_tarball(&archive, b"busybox-v1\n");
        let sha_v1 = digest(&archive).unwrap();

        // Production entry points refuse any archive that misses the pinned digest before extraction.
        assert_eq!(
            verify_agent_rootfs_available(&candidate).unwrap_err().code,
            "artifact_digest_mismatch"
        );
        assert_eq!(
            ensure_agent_rootfs(&candidate).unwrap_err().code,
            "artifact_digest_mismatch"
        );
        assert!(!vmm_root(&candidate).join("agent-rootfs").exists());

        // Read-only availability check passes when the digest matches, without writing to disk.
        verify_agent_rootfs_available_with_expected_sha(&candidate, &sha_v1).unwrap();
        assert!(!vmm_root(&candidate).join("agent-rootfs").exists());

        // First ensure extracts into providers/hack-vmm/agent-rootfs with exact modes & symlinks.
        let extracted = ensure_agent_rootfs_with_expected_sha(&candidate, &sha_v1).unwrap();
        assert_eq!(extracted, vmm_root(&candidate).join("agent-rootfs"));
        assert_eq!(
            fs::read(extracted.join("bin/busybox")).unwrap(),
            b"busybox-v1\n"
        );
        assert_eq!(
            fs::symlink_metadata(extracted.join("bin/busybox"))
                .unwrap()
                .mode()
                & 0o777,
            0o755
        );
        assert_eq!(
            fs::read_link(extracted.join("bin/sh")).unwrap(),
            Path::new("/bin/busybox")
        );
        assert_eq!(
            fs::symlink_metadata(extracted.join("var/empty"))
                .unwrap()
                .mode()
                & 0o777,
            0o500
        );

        // Second call reuses existing extraction.
        assert_eq!(
            ensure_agent_rootfs_with_expected_sha(&candidate, &sha_v1).unwrap(),
            extracted
        );

        // Updating the staged archive refreshes atomically even with read-only var/empty (0o500).
        write_tarball(&archive, b"busybox-v2\n");
        let sha_v2 = digest(&archive).unwrap();
        assert_eq!(
            ensure_agent_rootfs_with_expected_sha(&candidate, &sha_v1)
                .unwrap_err()
                .code,
            "artifact_digest_mismatch"
        );
        let refreshed = ensure_agent_rootfs_with_expected_sha(&candidate, &sha_v2).unwrap();
        assert_eq!(refreshed, extracted);
        assert_eq!(
            fs::read(refreshed.join("bin/busybox")).unwrap(),
            b"busybox-v2\n"
        );

        remove_tree_no_follow(&root);
    }

    #[test]
    fn extract_agent_rootfs_archive_refuses_directory_entry_after_same_path_symlink() {
        let root = fixture();
        let outside = root.join("outside-target");
        fs::create_dir_all(&outside).unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o700)).unwrap();

        let archive_path = root.join("symlink-dir-collision.tar.gz");
        {
            let file = File::create(&archive_path).unwrap();
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut builder = tar::Builder::new(encoder);

            let mut link_hdr = tar::Header::new_gnu();
            link_hdr.set_entry_type(tar::EntryType::Symlink);
            link_hdr.set_size(0);
            link_hdr.set_mode(0o777);
            link_hdr.set_cksum();
            builder
                .append_link(&mut link_hdr, "agent-rootfs/escape", &outside)
                .unwrap();

            let mut dir_hdr = tar::Header::new_gnu();
            dir_hdr.set_entry_type(tar::EntryType::Directory);
            dir_hdr.set_size(0);
            dir_hdr.set_mode(0o777);
            dir_hdr.set_cksum();
            builder
                .append_data(&mut dir_hdr, "agent-rootfs/escape", std::io::empty())
                .unwrap();

            let encoder = builder.into_inner().unwrap();
            encoder.finish().unwrap();
        }

        let staging = root.join("staging");
        fs::DirBuilder::new().mode(0o700).create(&staging).unwrap();
        let err = extract_agent_rootfs_archive(&archive_path, &staging).unwrap_err();
        assert_eq!(err.code, "artifact_invalid");
        assert_eq!(
            fs::symlink_metadata(&outside).unwrap().mode() & 0o777,
            0o700,
            "outside symlink target directory mode must never be modified"
        );

        remove_tree_no_follow(&root);
    }

    /// The pruned pin of a prepared fixture: the same tree, with `README.txt` never published.
    fn pruned(pin: &TreePin) -> TreePin {
        TreePin {
            pruned: &["README.txt"],
            ..*pin
        }
    }

    #[test]
    fn pruning_removes_only_top_level_regular_files_and_tolerates_absence() {
        let root = fixture();
        let tree = root.join("tree");
        fs::create_dir(&tree).unwrap();
        fs::write(tree.join("ctr"), b"client").unwrap();
        fs::write(tree.join("dockerd"), b"daemon").unwrap();
        let pin = TreePin {
            pruned: &["ctr", "absent"],
            ..ENGINE
        };
        prune_extracted(&tree, &pin).unwrap();
        assert!(!tree.join("ctr").exists());
        assert!(tree.join("dockerd").is_file());
        // Pruning is idempotent once the entry is gone.
        prune_extracted(&tree, &pin).unwrap();
        // A symlink or a directory at a pruned name is not the pinned archive.
        std::os::unix::fs::symlink("dockerd", tree.join("ctr")).unwrap();
        assert_eq!(
            prune_extracted(&tree, &pin).unwrap_err().code,
            "artifact_invalid"
        );
        assert!(fs::symlink_metadata(tree.join("ctr")).unwrap().is_symlink());
        fs::remove_file(tree.join("ctr")).unwrap();
        fs::create_dir(tree.join("ctr")).unwrap();
        assert_eq!(
            prune_extracted(&tree, &pin).unwrap_err().code,
            "artifact_invalid"
        );
        assert!(tree.join("dockerd").is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn repair_reproduces_a_record_taken_before_an_entry_was_pruned() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        let old = tree_fixture::prepare(&candidate, &root);
        let pin = pruned(&old);
        let prepared = providers(&candidate).join(pin.directory);
        let record: Artifact = state::read(&providers(&candidate).join(pin.record)).unwrap();
        // The home recorded the unpruned tree; the executor now prunes README.txt. The intact
        // tree still verifies and repair reports it unchanged.
        verify_tree(&candidate, &pin).unwrap();
        let lease = lease(&candidate);
        assert!(
            !repair_tree(&candidate, &pin, &lease)
                .unwrap()
                .unwrap()
                .repaired
        );
        // A damaged tree is re-prepared to exactly the recorded (unpruned) tree.
        fs::remove_file(prepared.join("lib/libfixture.dylib")).unwrap();
        let repaired = repair_tree(&candidate, &pin, &lease).unwrap().unwrap();
        assert!(repaired.repaired);
        assert_eq!(repaired.tree_sha256, record.tree_sha256);
        assert!(prepared.join("README.txt").is_file());
        assert!(prepared.join("lib/libfixture.dylib").is_file());
        verify_tree(&candidate, &pin).unwrap();
        let after: Artifact = state::read(&providers(&candidate).join(pin.record)).unwrap();
        assert_eq!(after.tree_sha256, record.tree_sha256);
        assert!(repair_staging(&candidate).is_empty());
        drop(lease);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn repair_reproduces_a_pruned_tree_without_the_pruned_entry() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        let old = tree_fixture::prepare(&candidate, &root);
        let pin = pruned(&old);
        let prepared = providers(&candidate).join(pin.directory);
        // A home prepared by a pruning executor: the published tree lacks the entry and the
        // record names that tree.
        fs::remove_file(prepared.join("README.txt")).unwrap();
        let pruned_digest = tree_digest(&prepared).unwrap();
        let mut record: Artifact = state::read(&providers(&candidate).join(pin.record)).unwrap();
        assert_ne!(record.tree_sha256, pruned_digest);
        record.tree_sha256 = pruned_digest.clone();
        state::write(&providers(&candidate).join(pin.record), &record).unwrap();
        verify_tree(&candidate, &pin).unwrap();
        let lease = lease(&candidate);
        assert!(
            !repair_tree(&candidate, &pin, &lease)
                .unwrap()
                .unwrap()
                .repaired
        );
        // Damaged: the re-extraction carries README.txt again and repair prunes it, so the
        // tree matches the record; the retained archive is untouched.
        fs::write(prepared.join("lib/libfixture.dylib"), b"changed").unwrap();
        let repaired = repair_tree(&candidate, &pin, &lease).unwrap().unwrap();
        assert!(repaired.repaired);
        assert_eq!(repaired.tree_sha256, pruned_digest);
        assert!(!prepared.join("README.txt").exists());
        assert_eq!(
            fs::read(prepared.join("lib/libfixture.dylib")).unwrap(),
            b"fixture library"
        );
        verify_tree(&candidate, &pin).unwrap();
        let retained = providers(&candidate).join(repaired.retained_changed_tree.unwrap());
        assert_eq!(
            fs::read(retained.join("lib/libfixture.dylib")).unwrap(),
            b"changed"
        );
        assert_eq!(
            digest(&providers(&candidate).join(pin.staging).join(pin.archive)).unwrap(),
            pin.archive_sha256
        );
        assert!(repair_staging(&candidate).is_empty());
        // A pin without the entry in the archive at all repairs the same way.
        drop(lease);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_in_place_upgrade_publishes_the_pruned_tree_and_records_its_digest() {
        let root = fixture();
        let candidate = Candidate::discover(&root).unwrap();
        let old = tree_fixture::prepare(&candidate, &root);
        let (archive, unpruned) = upgrade_fixture(&root, &old, "rebuilt", |tree| {
            fs::write(tree.join("lib/libfixture.dylib"), b"patched").unwrap();
        });
        let pin = pruned(&unpruned);
        let prepared = providers(&candidate).join(pin.directory);
        let lease = lease(&candidate);
        let upgraded = upgrade_tree(&candidate, &pin, &archive, &lease).unwrap();
        assert!(upgraded.upgraded);
        assert!(!prepared.join("README.txt").exists());
        assert_eq!(
            fs::read(prepared.join("lib/libfixture.dylib")).unwrap(),
            b"patched"
        );
        assert_eq!(upgraded.tree_sha256, tree_digest(&prepared).unwrap());
        let record: Artifact = state::read(&providers(&candidate).join(pin.record)).unwrap();
        assert_eq!(record.tree_sha256, upgraded.tree_sha256);
        verify_tree(&candidate, &pin).unwrap();
        // The previous tree was the recorded one, so it was removed, not retained.
        assert!(upgraded.retained_previous_tree.is_none());
        // Repair of the upgraded home reproduces the pruned tree.
        fs::remove_file(prepared.join("provider-bin")).unwrap();
        let repaired = repair_tree(&candidate, &pin, &lease).unwrap().unwrap();
        assert!(repaired.repaired);
        assert!(!prepared.join("README.txt").exists());
        assert!(prepared.join("provider-bin").is_file());
        verify_tree(&candidate, &pin).unwrap();
        drop(lease);
        fs::remove_dir_all(root).unwrap();
    }
}
