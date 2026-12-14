//! Hack-owned `hack-vmm` machine CLI transport implementing the lifecycle `VmBackend` trait.
//!
//! Invokes Hack's dedicated `hack-vmm` binary carrying `com.apple.security.hypervisor`
//! (macOS) or `/dev/kvm` (Linux). Admission, leases, durable intent, identity checks,
//! and crash recovery remain owned by `lifecycle`.

use super::{BootAgent, FreshCreate, MachineSpec, StartPermit, VmBackend, root as pool_root};
use crate::provider::vm_backend::{HackVmmBackend, VmBackendKind};
use crate::provider::{NetworkIntent, identity, process, state, state::Owner};
use crate::{Candidate, CandidateError};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MACHINE_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
const SPARSE_BLOCK_BYTES: usize = 4096;
const DECOMPRESS_BUFFER_BYTES: usize = 1024 * 1024;

/// Directory holding `hack-vmm` machine definitions and runtime state inside the pool.
pub(in crate::provider::lifecycle) fn vmm_root(candidate: &Candidate) -> PathBuf {
    pool_root(candidate).join("hack-vmm")
}

/// Path to legacy SmolVM's SQLite database inside the pool's private `$HOME`
/// (retained for read-only detection of pre-upgrade `next.36` pools).
pub(in crate::provider) fn smolvm_database_path(candidate: &Candidate) -> PathBuf {
    let home = pool_root(candidate).join("home");
    #[cfg(target_os = "macos")]
    {
        home.join("Library/Application Support/smolvm/server/smolvm.db")
    }
    #[cfg(not(target_os = "macos"))]
    {
        home.join(".local/share/smolvm/server/smolvm.db")
    }
}

/// Determine the VM backend for this pool (`hack-vmm`).
pub(in crate::provider) fn pool_backend_kind(
    _candidate: &Candidate,
    _owner: &Owner,
) -> Result<VmBackendKind, CandidateError> {
    VmBackendKind::from_environment()
}

/// Resolve the provider binary path for [`VmBackendKind::HackVmm`].
pub(in crate::provider::lifecycle) fn provider_binary_for_kind(
    candidate: &Candidate,
    _kind: VmBackendKind,
) -> PathBuf {
    HackVmmBackend::resolve(candidate)
        .map(|b| b.binary().to_path_buf())
        .unwrap_or_else(|_| candidate.state_root.join("providers/hack-vmm/bin/hack-vmm"))
}

/// Resolve the expected provider binary path for an existing pool `owner`.
///
/// If a pre-upgrade `next.36` pool recorded the pinned legacy `smolvm-bin` process inside
/// `providers/smolvm-1.35.4-darwin-arm64/smolvm-bin`, preserve that executable path so
/// `runtime down` / `runtime recover` can still terminate it cleanly during upgrade.
pub(in crate::provider) fn provider_binary_for_owner(
    candidate: &Candidate,
    owner: &Owner,
) -> PathBuf {
    let active = provider_binary_for_offline_recovery(candidate, owner);
    // An upgrade changes the launch target, not the running process. An
    // unproven alternate path must still mismatch the active expectation.
    if let Some(process) = &owner.process
        && process.executable != active
        && owner.checkout == candidate.checkout
        && let Some(retained) =
            crate::provider::artifact::retained_vmm::resolve(candidate, &process.executable)
    {
        return retained;
    }
    active
}

/// Offline repairs rely on absence scans covering the active and legacy
/// executables only. A retained bundle must not widen their authority.
pub(in crate::provider) fn provider_binary_for_offline_recovery(
    candidate: &Candidate,
    owner: &Owner,
) -> PathBuf {
    crate::provider::artifact::legacy_smolvm_owner_binary(candidate, owner)
        .unwrap_or_else(|| active_provider_binary_path(candidate))
}

/// Deterministic provider binary path for read-only identity inspection when no `Owner`
/// has been loaded yet, without failing when `hack-vmm` has not been installed into a test
/// candidate root.
pub(in crate::provider::lifecycle) fn active_provider_binary_path(
    candidate: &Candidate,
) -> PathBuf {
    provider_binary_for_kind(candidate, VmBackendKind::HackVmm)
}

/// Return true if either the active `hack-vmm` binary or a retained pre-upgrade
/// `smolvm-bin` binary for this candidate is currently running.
pub(in crate::provider::lifecycle) fn any_provider_executable_running(
    candidate: &Candidate,
) -> Result<bool, CandidateError> {
    let active = active_provider_binary_path(candidate);
    if identity::executable_running(&active)? {
        return Ok(true);
    }
    let legacy = crate::provider::artifact::legacy_smolvm_root(candidate).join("smolvm-bin");
    identity::executable_running(&legacy)
}

/// Resolve the static `hack-vm-agent` binary staged alongside `hack-vmm` or in the provider tree.
pub(in crate::provider::lifecycle) fn resolve_agent_binary(
    candidate: &Candidate,
    vmm_binary: &Path,
) -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("HACK_VM_AGENT_BINARY") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_absolute() && p.is_file() {
                return Some(p);
            }
        }
    }
    let mut candidates = Vec::new();
    if let Some(dir) = vmm_binary.parent() {
        candidates.push(dir.join("hack-vm-agent"));
    }
    candidates.push(
        candidate
            .state_root
            .join("providers/hack-vmm/bin/hack-vm-agent"),
    );
    candidates.into_iter().find(|p| p.is_file())
}

/// Hack-owned `hack-vmm` CLI bound to one pool machine identity.
pub(in crate::provider::lifecycle) struct HackVmmCli<'a> {
    candidate: &'a Candidate,
    owner: &'a Owner,
    backend: HackVmmBackend,
}

impl<'a> HackVmmCli<'a> {
    pub(in crate::provider::lifecycle) fn resolve(
        candidate: &'a Candidate,
        owner: &'a Owner,
    ) -> Result<Self, CandidateError> {
        let backend = HackVmmBackend::resolve(candidate)?;
        Ok(Self {
            candidate,
            owner,
            backend,
        })
    }

    fn command(&self) -> std::process::Command {
        build_command(
            self.candidate,
            self.owner,
            self.backend.binary(),
            self.backend.libkrun_path(),
        )
    }

    fn invoke(&self, arguments: &[String]) -> Result<String, CandidateError> {
        let mut command = self.command();
        let arg_refs: Vec<&str> = arguments.iter().map(String::as_str).collect();
        let output = process::capture(command.args(&arg_refs), MACHINE_COMMAND_TIMEOUT)?;
        if output.status.success() {
            return String::from_utf8(output.stdout).map_err(|_| {
                CandidateError::new("provider_protocol", "Non-UTF8 hack-vmm response.")
            });
        }
        let shares = self.owner.project_shares();
        let roots: Vec<&Path> = shares.iter().map(|share| share.project.as_path()).collect();
        let err = CandidateError::new(
            "provider_command_failed",
            format!(
                "Provider command exited {}; no automatic retry. {}",
                output.status,
                String::from_utf8_lossy(&output.stderr[..output.stderr.len().min(8192)]).trim()
            ),
        );
        Err(crate::provider::provider_line::attach(
            err,
            &output.stderr,
            self.candidate,
            &self.owner.short_home,
            &roots,
        ))
    }
}

pub(in crate::provider::lifecycle) fn build_command(
    candidate: &Candidate,
    owner: &Owner,
    binary: &Path,
    libkrun: Option<&Path>,
) -> std::process::Command {
    let mut command = process::clean_command(binary);
    command
        .env("HOME", &owner.short_home)
        .env("TMPDIR", pool_root(candidate).join("tmp"));
    if let Some(libkrun) = libkrun {
        if let Some(parent) = libkrun.parent() {
            #[cfg(target_os = "macos")]
            command.env("DYLD_LIBRARY_PATH", parent);
            #[cfg(not(target_os = "macos"))]
            command.env("LD_LIBRARY_PATH", parent);
        }
    }
    if matches!(
        &owner.network,
        NetworkIntent::ApprovedHosts { .. } | NetworkIntent::Internet
    ) {
        command.env("SMOLVM_EGRESS_FLOOR", "strict");
    }
    let policy = owner.reclamation.unwrap_or_default();
    command
        .env(
            "SMOLVM_BALLOON_RECLAIM",
            if policy.enabled { "1" } else { "0" },
        )
        .env("SMOLVM_IDLE_RECLAIM", "0");
    if crate::provider::hot_reload::Choice::off(owner.hot_reload) {
        command.env("HACK_VMM_NO_HOT_RELOAD", "1");
    }
    if let Some(skip) = owner.hot_reload_skip.as_deref() {
        command.env(crate::provider::hot_reload::PROVIDER_SKIP_SWITCH, skip);
    }
    command
}

fn pinned_template_logical_len(expanded_name: &str) -> Option<u64> {
    crate::provider::disk_template::PINNED
        .iter()
        .find(|template| template.name == expanded_name)
        .map(|template| template.logical_len)
}

/// Returns true when this pool has an actual `hack-vmm` machine (`machine.json` created by
/// `HackVmmCli::create`) whose profile requests a disk strictly smaller than the pinned stock
/// template (e.g., `Profile::Research` 4 GiB < 20/10 GiB) and `prepare_machine_disks` created
/// those blank sparse disks at the exact profile sizes without expanding stock templates.
pub(in crate::provider::lifecycle) fn owns_blank_profile_disks(
    candidate: &Candidate,
    owner: &Owner,
) -> bool {
    if !vmm_root(candidate)
        .join("machines")
        .join(&owner.machine)
        .join("machine.json")
        .is_file()
    {
        return false;
    }
    let storage_bytes = u64::from(owner.profile.storage_gib()) * 1024 * 1024 * 1024;
    let overlay_bytes = u64::from(owner.profile.overlay_gib()) * 1024 * 1024 * 1024;
    let storage_skipped = pinned_template_logical_len("storage-template.ext4")
        .is_some_and(|storage_len| storage_bytes < storage_len);
    let overlay_skipped = pinned_template_logical_len("overlay-template.ext4")
        .is_some_and(|overlay_len| overlay_bytes < overlay_len);
    if !storage_skipped && !overlay_skipped {
        return false;
    }
    let Ok(disk_dir) = owner.real_data_dir(candidate) else {
        return false;
    };
    let disk_has_len = |name: &str, expected: u64| {
        fs::symlink_metadata(disk_dir.join(name))
            .is_ok_and(|meta| meta.file_type().is_file() && meta.len() == expected)
    };
    (!storage_skipped || disk_has_len("storage.raw", storage_bytes))
        && (!overlay_skipped || disk_has_len("overlay.raw", overlay_bytes))
}

/// Ensure `storage.raw` and `overlay.raw` exist in `owner.real_data_dir(candidate)` with
/// the exact profile byte lengths before launching `hack-vmm machine start`.
///
/// - If both raw disks already exist (e.g. restart of an adopted pool), leaves them untouched.
/// - If a disk's profile size is smaller than the compressed template's uncompressed size
///   (from the zstd frame header or pinned template metadata) and no expanded template exists
///   yet, skips decompressing that template and atomically creates a blank sparse `0o600` disk
///   of the exact profile size (the guest agent formats it).
/// - Otherwise expands missing `*.ext4.zst` templates into `$HOME/.smolvm/*.ext4` in parallel
///   and clones/copies them to `storage.raw` / `overlay.raw` at profile size.
fn prepare_machine_disks(candidate: &Candidate, owner: &Owner) -> Result<(), CandidateError> {
    let disk_dir = owner.real_data_dir(candidate)?;
    state::private_directory(&disk_dir)?;
    let storage_raw = disk_dir.join("storage.raw");
    let overlay_raw = disk_dir.join("overlay.raw");
    if storage_raw.try_exists().map_err(state::io)?
        && overlay_raw.try_exists().map_err(state::io)?
    {
        return Ok(());
    }

    let templates_dir = pool_root(candidate).join("home/.smolvm");
    state::private_directory(&templates_dir)?;

    let storage_bytes = u64::from(owner.profile.storage_gib()) * 1024 * 1024 * 1024;
    let overlay_bytes = u64::from(owner.profile.overlay_gib()) * 1024 * 1024 * 1024;
    let storage_template_len = pinned_template_logical_len("storage-template.ext4");
    let overlay_template_len = pinned_template_logical_len("overlay-template.ext4");

    std::thread::scope(|scope| {
        let storage_handle = scope.spawn(|| {
            prepare_single_disk(
                &templates_dir,
                "storage-template.ext4.zst",
                "storage-template.ext4",
                &storage_raw,
                storage_bytes,
                storage_template_len,
            )
        });
        let overlay_result = prepare_single_disk(
            &templates_dir,
            "overlay-template.ext4.zst",
            "overlay-template.ext4",
            &overlay_raw,
            overlay_bytes,
            overlay_template_len,
        );
        let storage_result = storage_handle.join().map_err(|_| {
            CandidateError::new(
                "provider_state",
                "Storage disk preparation worker terminated unexpectedly.",
            )
        })?;
        storage_result?;
        overlay_result
    })
}

fn prepare_single_disk(
    templates_dir: &Path,
    compressed_name: &str,
    expanded_name: &str,
    raw_path: &Path,
    target_bytes: u64,
    known_template_bytes: Option<u64>,
) -> Result<(), CandidateError> {
    if raw_path.try_exists().map_err(state::io)? {
        return Ok(());
    }
    let expanded_path = templates_dir.join(expanded_name);
    if !expanded_path.try_exists().map_err(state::io)? {
        let compressed_path = templates_dir.join(compressed_name);
        if !compressed_path.try_exists().map_err(state::io)? {
            return create_blank_sparse_disk_atomic(raw_path, target_bytes);
        }
        if zst_frame_content_size(&compressed_path)
            .or(known_template_bytes)
            .is_some_and(|template_len| target_bytes < template_len)
        {
            return create_blank_sparse_disk_atomic(raw_path, target_bytes);
        }
        expand_zst_sparse_atomic(&compressed_path, &expanded_path)?;
    }

    materialize_disk_from_template(&expanded_path, raw_path, target_bytes)
}

/// Peek the first zstd frame's declared uncompressed content size without decompressing.
/// Returns `None` when the header omits content size or cannot be read (callers then
/// fall back to pinned template metadata or full decompression).
fn zst_frame_content_size(source: &Path) -> Option<u64> {
    let mut input = File::open(source).ok()?;
    let mut frame_decoder = ruzstd::decoding::FrameDecoder::new();
    frame_decoder.reset(&mut input).ok()?;
    Some(frame_decoder.content_size()).filter(|&size| size > 0)
}

/// Atomically create a blank `0o600` sparse disk image of exact byte length `target_bytes`;
/// `hack-vm-agent` formats fresh blank disks with `mkfs.ext4` during guest bootstrap.
fn create_blank_sparse_disk_atomic(
    destination: &Path,
    target_bytes: u64,
) -> Result<(), CandidateError> {
    let parent = destination.parent().ok_or_else(|| {
        CandidateError::new("provider_state", "Disk path has no parent directory.")
    })?;
    let file_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("disk.raw");
    let temp = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&temp);

    let result = (|| -> Result<(), CandidateError> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .map_err(state::io)?;
        file.set_len(target_bytes).map_err(state::io)?;
        file.sync_all().map_err(state::io)?;
        drop(file);
        fs::rename(&temp, destination).map_err(state::io)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Fast word-at-a-time check for an all-zero slice without `unsafe` or panics.
#[inline]
fn is_all_zero(chunk: &[u8]) -> bool {
    let mut chunks = chunk.chunks_exact(16);
    for block in &mut chunks {
        if let Ok(bytes) = <[u8; 16]>::try_from(block) {
            if u128::from_ne_bytes(bytes) != 0 {
                return false;
            }
        }
    }
    chunks.remainder().iter().all(|&byte| byte == 0)
}

/// Sparse file writer that coalesces contiguous all-zero 4 KiB pages into a single deferred
/// `seek(SeekFrom::Current(...))` and contiguous non-zero pages into a single `write_all`.
struct SparseWriter {
    file: File,
    pending_hole_bytes: u64,
    logical_len: u64,
    #[cfg(test)]
    seeks: usize,
}

impl SparseWriter {
    fn new(file: File) -> Self {
        Self {
            file,
            pending_hole_bytes: 0,
            logical_len: 0,
            #[cfg(test)]
            seeks: 0,
        }
    }

    fn write_buffer(&mut self, data: &[u8]) -> Result<(), CandidateError> {
        let mut run_start: Option<usize> = None;
        let mut offset = 0_usize;
        while offset < data.len() {
            let end = (offset + SPARSE_BLOCK_BYTES).min(data.len());
            let page = &data[offset..end];
            if is_all_zero(page) {
                if let Some(start) = run_start.take() {
                    self.flush_data(&data[start..offset])?;
                }
                self.pending_hole_bytes = self
                    .pending_hole_bytes
                    .checked_add(page.len() as u64)
                    .ok_or_else(|| {
                        CandidateError::new(
                            "disk_template_untrusted",
                            "Decompressed disk template size overflow.",
                        )
                    })?;
            } else if run_start.is_none() {
                run_start = Some(offset);
            }
            offset = end;
        }
        if let Some(start) = run_start {
            self.flush_data(&data[start..data.len()])?;
        }
        self.logical_len = self
            .logical_len
            .checked_add(data.len() as u64)
            .ok_or_else(|| {
                CandidateError::new(
                    "disk_template_untrusted",
                    "Decompressed disk template size overflow.",
                )
            })?;
        Ok(())
    }

    fn flush_data(&mut self, bytes: &[u8]) -> Result<(), CandidateError> {
        if self.pending_hole_bytes > 0 {
            let skip = i64::try_from(self.pending_hole_bytes).map_err(|_| {
                CandidateError::new(
                    "disk_template_untrusted",
                    "Decompressed disk template hole offset overflow.",
                )
            })?;
            self.file.seek(SeekFrom::Current(skip)).map_err(state::io)?;
            #[cfg(test)]
            {
                self.seeks += 1;
            }
            self.pending_hole_bytes = 0;
        }
        self.file.write_all(bytes).map_err(state::io)?;
        Ok(())
    }

    fn finish(self) -> Result<(), CandidateError> {
        self.file.set_len(self.logical_len).map_err(state::io)?;
        self.file.sync_all().map_err(state::io)?;
        Ok(())
    }
}

/// Atomically decompress a `.zst` ext4 template into a sparse `0o600` file, coalescing
/// contiguous all-zero 4 KiB pages into deferred holes so disk usage and syscall overhead
/// stay minimal while preserving exact logical content and length.
fn expand_zst_sparse_atomic(source: &Path, destination: &Path) -> Result<(), CandidateError> {
    let parent = destination.parent().ok_or_else(|| {
        CandidateError::new("provider_state", "Template path has no parent directory.")
    })?;
    let file_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("template");
    let temp = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&temp);

    let result = (|| -> Result<(), CandidateError> {
        let input = BufReader::with_capacity(
            DECOMPRESS_BUFFER_BYTES,
            File::open(source).map_err(state::io)?,
        );
        let mut decoder = ruzstd::decoding::StreamingDecoder::new(input).map_err(|error| {
            CandidateError::new(
                "disk_template_untrusted",
                format!("Failed to decode compressed disk template {file_name}: {error}"),
            )
        })?;
        let output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .map_err(state::io)?;
        let mut writer = SparseWriter::new(output);
        let mut buf = vec![0_u8; DECOMPRESS_BUFFER_BYTES];

        loop {
            let mut filled = 0_usize;
            while filled < buf.len() {
                let read = decoder.read(&mut buf[filled..]).map_err(|error| {
                    CandidateError::new(
                        "disk_template_untrusted",
                        format!("Failed while decompressing disk template {file_name}: {error}"),
                    )
                })?;
                if read == 0 {
                    break;
                }
                filled += read;
            }
            if filled == 0 {
                break;
            }
            writer.write_buffer(&buf[..filled])?;
            if filled < buf.len() {
                break;
            }
        }
        writer.finish()?;
        fs::rename(&temp, destination).map_err(state::io)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Clone (APFS CoW) or sparse-copy `template` to `destination` atomically with mode `0o600`
/// and exact byte length `target_bytes`.
///
/// - When `target_bytes > template_len` (e.g. Development 20 GiB -> 32 GiB), grows the file
///   via `set_len` so the guest can mount and online-expand ext4 via `resize2fs`.
/// - When `target_bytes < template_len` (e.g. Research 4 GiB < 20 GiB/10 GiB), truncates to
///   0 and extends to `target_bytes` so the guest's `hack-vm-agent` formats a clean ext4
///   filesystem of the exact profile size instead of mounting a truncated superblock.
fn materialize_disk_from_template(
    template: &Path,
    destination: &Path,
    target_bytes: u64,
) -> Result<(), CandidateError> {
    let template_len = fs::metadata(template).map_err(state::io)?.len();
    if target_bytes < template_len {
        return create_blank_sparse_disk_atomic(destination, target_bytes);
    }
    let parent = destination.parent().ok_or_else(|| {
        CandidateError::new("provider_state", "Disk path has no parent directory.")
    })?;
    let file_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("disk.raw");
    let temp = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&temp);

    let result = (|| -> Result<(), CandidateError> {
        if crate::provider::prepared_base::clone_file(template, &temp).is_err() {
            let _ = fs::remove_file(&temp);
            sparse_copy_file(template, &temp)?;
        }
        fs::set_permissions(&temp, fs::Permissions::from_mode(0o600)).map_err(state::io)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&temp)
            .map_err(state::io)?;
        let current_len = file.metadata().map_err(state::io)?.len();
        if current_len != target_bytes {
            file.set_len(target_bytes).map_err(state::io)?;
        }
        file.sync_all().map_err(state::io)?;
        drop(file);
        fs::rename(&temp, destination).map_err(state::io)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn sparse_copy_file(source: &Path, destination: &Path) -> Result<(), CandidateError> {
    let mut input = BufReader::with_capacity(
        DECOMPRESS_BUFFER_BYTES,
        File::open(source).map_err(state::io)?,
    );
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(destination)
        .map_err(state::io)?;
    let mut writer = SparseWriter::new(output);
    let mut buf = vec![0_u8; DECOMPRESS_BUFFER_BYTES];
    loop {
        let mut filled = 0_usize;
        while filled < buf.len() {
            let read = input.read(&mut buf[filled..]).map_err(state::io)?;
            if read == 0 {
                break;
            }
            filled += read;
        }
        if filled == 0 {
            break;
        }
        writer.write_buffer(&buf[..filled])?;
        if filled < buf.len() {
            break;
        }
    }
    writer.finish()
}

impl HackVmmCli<'_> {
    /// Materialize `run/smolvm/hack-vmm/machines/<name>/machine.json` from a verified
    /// pre-upgrade `next.36` pool whose disks (`storage.raw`/`overlay.raw`) already exist.
    /// Calls `hack-vmm machine create`, which writes only `machine.json` and never alters
    /// existing disks.
    pub(in crate::provider::lifecycle) fn migrate_from_legacy(
        &self,
        spec: &MachineSpec,
    ) -> Result<(), CandidateError> {
        self.create_machine_record(spec)
    }

    fn create_machine_record(&self, spec: &MachineSpec) -> Result<(), CandidateError> {
        self.invoke(&self.create_arguments(spec)?).map(drop)
    }

    pub(in crate::provider::lifecycle) fn create_arguments(
        &self,
        spec: &MachineSpec,
    ) -> Result<Vec<String>, CandidateError> {
        let socket_data_dir = self.owner.data_dir();
        let disk_data_dir = self.owner.real_data_dir(self.candidate)?;
        let agent_bin =
            super::super::boot_agent::for_create(self.candidate, self.backend.binary())?;
        build_create_arguments(
            &vmm_root(self.candidate),
            &pool_root(self.candidate).join("rootfs"),
            &socket_data_dir,
            &disk_data_dir,
            &self.owner.machine,
            &self.owner.token,
            Some(&agent_bin),
            spec,
        )
    }
}

impl VmBackend for HackVmmCli<'_> {
    fn create(&self, spec: &MachineSpec, _fresh: FreshCreate) -> Result<(), CandidateError> {
        self.create_machine_record(spec)
    }

    fn start(&self, _permit: StartPermit, agent: BootAgent) -> Result<(), CandidateError> {
        prepare_machine_disks(self.candidate, self.owner)?;
        let mut args = vec![
            "machine".to_owned(),
            "start".to_owned(),
            "--boot-agent".to_owned(),
            agent.path,
            agent.sha256,
            agent.machine_sha256,
            "--root".to_owned(),
            vmm_root(self.candidate).display().to_string(),
            "--name".to_owned(),
            self.owner.machine.clone(),
            "--data-dir".to_owned(),
            self.owner.data_dir().display().to_string(),
            "--timeout-ms".to_owned(),
            "30000".to_owned(),
            "--json".to_owned(),
        ];
        if let Some(libkrun) = self.backend.libkrun_path() {
            args.push("--libkrun".to_owned());
            args.push(libkrun.display().to_string());
        }
        let _stdout = self.invoke(&args)?;
        Ok(())
    }

    fn stop(&self) -> Result<(), CandidateError> {
        let args = vec![
            "machine".to_owned(),
            "stop".to_owned(),
            "--root".to_owned(),
            vmm_root(self.candidate).display().to_string(),
            "--name".to_owned(),
            self.owner.machine.clone(),
            "--timeout-ms".to_owned(),
            "15000".to_owned(),
            "--json".to_owned(),
        ];
        self.invoke(&args).map(drop)
    }

    fn delete_forced(&self) -> Result<(), CandidateError> {
        let machine_dir = vmm_root(self.candidate)
            .join("machines")
            .join(&self.owner.machine);
        let machine_json = machine_dir.join("machine.json");
        let has_vmm_record = match fs::symlink_metadata(&machine_json) {
            Ok(meta) if !meta.file_type().is_symlink() && meta.is_file() => true,
            Ok(_) => {
                return Err(CandidateError::new(
                    "provider_config_invalid",
                    "Machine record must be a regular non-symlink file.",
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(state::io(error)),
        };
        if has_vmm_record {
            let args = vec![
                "machine".to_owned(),
                "delete".to_owned(),
                "--root".to_owned(),
                vmm_root(self.candidate).display().to_string(),
                "--name".to_owned(),
                self.owner.machine.clone(),
                "--force".to_owned(),
                "--json".to_owned(),
            ];
            self.invoke(&args).map(drop)?;
        } else {
            remove_incomplete_machine_directory(self.candidate, self.owner)?;
        }
        // Clean up any pre-Phase-3 (`next.36`) legacy SmolVM database record left by an
        // interrupted first `up` before `owner.created` was persisted (HACK-3388).
        if smolvm_database_path(self.candidate)
            .try_exists()
            .map_err(state::io)?
        {
            crate::provider::config_audit::delete_legacy_machine_record(
                self.candidate,
                self.owner,
            )?;
        }
        Ok(())
    }

    fn enable_translation(&self) -> Result<(), CandidateError> {
        let args = vec![
            "machine".to_owned(),
            "update".to_owned(),
            "--root".to_owned(),
            vmm_root(self.candidate).display().to_string(),
            "--name".to_owned(),
            self.owner.machine.clone(),
            "--rosetta".to_owned(),
            "--json".to_owned(),
        ];
        self.invoke(&args).map(drop)
    }
}

/// Remove only an empty, user-owned incomplete machine directory. Caller holds the pool
/// lease and has proven no provider process is acting on it; unverified content is retained.
pub(in crate::provider::lifecycle) fn remove_incomplete_machine_directory(
    candidate: &Candidate,
    owner: &Owner,
) -> Result<(), CandidateError> {
    let machine_dir = vmm_root(candidate).join("machines").join(&owner.machine);
    crate::reject_aliased_state(machine_dir.parent().expect("machine parent"))?;
    // Never recursively remove unverified content, including partial create files or disks.
    match fs::symlink_metadata(&machine_dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(state::io(error)),
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err(CandidateError::new(
                "provider_config_invalid",
                "Machine directory must be a real non-symlink directory; inspect and remove the unexpected path under run/smolvm/hack-vmm/machines/ before retrying.",
            ));
        }
        Ok(meta) => {
            // SAFETY: geteuid has no preconditions and cannot fail.
            if meta.uid() != unsafe { libc::geteuid() } {
                return Err(CandidateError::new(
                    "provider_config_invalid",
                    "Incomplete hack-vmm machine directory is not owned by the current user; inspect and remove it before retrying.",
                ));
            }
            match fs::remove_dir(&machine_dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error)
                    if error.kind() == std::io::ErrorKind::DirectoryNotEmpty
                        || matches!(error.raw_os_error(), Some(libc::ENOTEMPTY | libc::EEXIST)) =>
                {
                    return Err(CandidateError::new(
                        "recovery_required",
                        "Incomplete hack-vmm machine directory exists without machine.json and still contains files or disks; inspect any leftover files under run/smolvm/hack-vmm/machines/, remove the incomplete directory once verified, and retry.",
                    ));
                }
                Err(error) => return Err(state::io(error)),
            }
        }
    }
    // Make removal durable before the owner can commit initializing. Also sync an existing
    // parent on replay when a process died after rmdir but before this sync.
    match File::open(machine_dir.parent().expect("machine parent")) {
        Ok(parent) => parent.sync_all().map_err(state::io)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(state::io(error)),
    }
    Ok(())
}

/// Dispatches lifecycle VM effects to `HackVmmCli`.
pub(in crate::provider::lifecycle) enum SelectedLifecycleBackend<'a> {
    HackVmm(HackVmmCli<'a>),
}

impl<'a> SelectedLifecycleBackend<'a> {
    pub(in crate::provider::lifecycle) fn resolve(
        candidate: &'a Candidate,
        owner: &'a Owner,
    ) -> Result<Self, CandidateError> {
        match pool_backend_kind(candidate, owner)? {
            VmBackendKind::HackVmm => Ok(Self::HackVmm(HackVmmCli::resolve(candidate, owner)?)),
        }
    }
}

impl VmBackend for SelectedLifecycleBackend<'_> {
    fn create(&self, spec: &MachineSpec, fresh: FreshCreate) -> Result<(), CandidateError> {
        match self {
            Self::HackVmm(vmm) => vmm.create(spec, fresh),
        }
    }

    fn start(&self, permit: StartPermit, agent: BootAgent) -> Result<(), CandidateError> {
        match self {
            Self::HackVmm(vmm) => vmm.start(permit, agent),
        }
    }

    fn stop(&self) -> Result<(), CandidateError> {
        match self {
            Self::HackVmm(vmm) => vmm.stop(),
        }
    }

    fn delete_forced(&self) -> Result<(), CandidateError> {
        match self {
            Self::HackVmm(vmm) => vmm.delete_forced(),
        }
    }

    fn enable_translation(&self) -> Result<(), CandidateError> {
        match self {
            Self::HackVmm(vmm) => vmm.enable_translation(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::provider::lifecycle) fn build_create_arguments(
    vmm_root_dir: &Path,
    rootfs_dir: &Path,
    socket_data_dir: &Path,
    disk_data_dir: &Path,
    machine: &str,
    token: &str,
    agent_bin: Option<&Path>,
    spec: &MachineSpec,
) -> Result<Vec<String>, CandidateError> {
    let mut args = vec![
        "machine".to_owned(),
        "create".to_owned(),
        "--root".to_owned(),
        vmm_root_dir.display().to_string(),
        "--name".to_owned(),
        machine.to_owned(),
        "--data-dir".to_owned(),
        socket_data_dir.display().to_string(),
        "--cpus".to_owned(),
        spec.cpus.to_string(),
        "--mem".to_owned(),
        spec.memory_mib.to_string(),
        "--storage-gib".to_owned(),
        spec.storage_gib.to_string(),
        "--overlay-gib".to_owned(),
        spec.overlay_gib.to_string(),
        "--storage-disk".to_owned(),
        disk_data_dir.join("storage.raw").display().to_string(),
        "--overlay-disk".to_owned(),
        disk_data_dir.join("overlay.raw").display().to_string(),
        "--rootfs".to_owned(),
        rootfs_dir.display().to_string(),
        "--label".to_owned(),
        format!("hack-local.owner={token}"),
    ];
    if let Some(agent) = agent_bin {
        args.push("--agent".to_owned());
        args.push(agent.display().to_string());
    }
    if let Some(engine) = &spec.engine_share {
        args.push("--volume".to_owned());
        args.push(format!("{}:/opt/hack-engine:ro", engine.display()));
        args.push("--expose-socket".to_owned());
        args.push(format!(
            "/run/hack-local/docker.sock:{}",
            socket_data_dir.join("docker.sock").display()
        ));
    }
    if spec.amd64_translation {
        args.push("--rosetta".to_owned());
    }
    for share in &spec.project_shares {
        share.validate()?;
        args.push("--volume".to_owned());
        args.push(share.argument());
    }
    match &spec.network {
        NetworkIntent::Isolated => {
            args.push("--net-mode".to_owned());
            args.push("isolated".to_owned());
        }
        NetworkIntent::Internet => {
            args.push("--net-mode".to_owned());
            args.push("internet".to_owned());
        }
        NetworkIntent::HostGateway => {
            args.push("--net-mode".to_owned());
            args.push("host-gateway".to_owned());
            args.push("--allow-cidr".to_owned());
            args.push("100.96.0.1/32".to_owned());
        }
        NetworkIntent::ApprovedHosts { hosts, cidrs } => {
            args.push("--net-mode".to_owned());
            args.push("approved-hosts".to_owned());
            for host in hosts {
                args.push("--allow-host".to_owned());
                args.push(host.clone());
            }
            for cidr in cidrs {
                args.push("--allow-cidr".to_owned());
                args.push(cidr.clone());
            }
        }
    }
    for guest_sock in &spec.exposed_sockets {
        let base_name = Path::new(guest_sock)
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                CandidateError::new(
                    "invalid_bridge_socket",
                    format!("Exposed guest socket path has no file name: {guest_sock}"),
                )
            })?;
        args.push("--expose-socket".to_owned());
        args.push(format!(
            "{guest_sock}:{}",
            socket_data_dir.join(base_name).display()
        ));
    }
    for (host, guest) in &spec.mounted_sockets {
        args.push("--mount-socket".to_owned());
        args.push(format!("{}:{guest}", host.display()));
    }
    args.push("--json".to_owned());
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::vm_backend::MAX_UNIX_SOCKET_PATH_BYTES;
    use serde_json::json;

    #[test]
    fn build_create_arguments_maps_full_machine_spec_deterministically() {
        let spec = MachineSpec {
            cpus: 4,
            memory_mib: 2048,
            storage_gib: 20,
            overlay_gib: 4,
            engine_share: Some(PathBuf::from("/opt/test/engine")),
            amd64_translation: true,
            project_shares: Vec::new(),
            network: NetworkIntent::approved_hosts(vec!["registry-1.docker.io".to_owned()])
                .unwrap(),
            exposed_sockets: vec!["/run/hb/00".to_owned()],
            mounted_sockets: vec![(PathBuf::from("/tmp/dep.sock"), "/run/hd/00".to_owned())],
        };
        let args = build_create_arguments(
            Path::new("/tmp/pool/hack-vmm"),
            Path::new("/tmp/pool/rootfs"),
            Path::new("/private/tmp/hkl-0123456789ab/Library/Caches/smolvm/vms/0123456789abcdef"),
            Path::new("/tmp/pool/real-data"),
            "hack-pool-1",
            "tok-abc",
            Some(Path::new("/tmp/bin/hack-vm-agent")),
            &spec,
        )
        .expect("create arguments should build");

        assert_eq!(args[0], "machine");
        assert_eq!(args[1], "create");
        assert!(args.contains(&"--rosetta".to_owned()));
        assert!(args.contains(&"hack-local.owner=tok-abc".to_owned()));
        assert!(args.contains(&"/opt/test/engine:/opt/hack-engine:ro".to_owned()));
        assert!(args.contains(
            &"/run/hack-local/docker.sock:/private/tmp/hkl-0123456789ab/Library/Caches/smolvm/vms/0123456789abcdef/docker.sock".to_owned()
        ));
        assert!(args.contains(
            &"/run/hb/00:/private/tmp/hkl-0123456789ab/Library/Caches/smolvm/vms/0123456789abcdef/00".to_owned()
        ));
        assert!(args.contains(&"/tmp/pool/real-data/storage.raw".to_owned()));
        assert!(args.contains(&"/tmp/pool/real-data/overlay.raw".to_owned()));
        assert!(args.contains(&"approved-hosts".to_owned()));
        assert!(args.contains(&"registry-1.docker.io".to_owned()));
        assert!(args.contains(&"/tmp/dep.sock:/run/hd/00".to_owned()));
        assert!(args.contains(&"/tmp/bin/hack-vm-agent".to_owned()));
    }

    #[test]
    fn build_create_arguments_keeps_all_unix_sockets_within_macos_limit_for_long_candidate_root() {
        let long_candidate_root = PathBuf::from(
            "/var/lib/hack-test/candidates/2026-12-08-phase2-acceptance-candidate-root-definitely-longer-than-103-bytes-fixture",
        );
        assert!(
            long_candidate_root.as_os_str().len() > MAX_UNIX_SOCKET_PATH_BYTES,
            "fixture candidate root must exceed sun_path budget"
        );
        let short_home = PathBuf::from("/private/tmp/hkl-abcdef012345");
        let owner: Owner = serde_json::from_value(json!({
            "version": 1,
            "checkout": long_candidate_root.display().to_string(),
            "token": "tok-long",
            "machine": "hack-local-0123456789abcdef",
            "short_home": short_home.display().to_string(),
            "created": false,
            "phase": "creating",
            "process": null,
            "storage": null,
            "overlay": null,
            "guest_boot_id": null,
            "daemon_pid": null,
            "daemon_start": null,
            "rootfs_digest": null
        }))
        .unwrap();
        let socket_data_dir = owner.data_dir();
        let disk_data_dir = long_candidate_root
            .join("run/smolvm")
            .join("home")
            .join("Library/Caches/smolvm/vms/0123456789abcdef");
        assert!(
            disk_data_dir.join("agent.sock").as_os_str().len() > MAX_UNIX_SOCKET_PATH_BYTES,
            "canonical data_dir would exceed macOS sun_path limit"
        );

        let spec = MachineSpec {
            cpus: 4,
            memory_mib: 6144,
            storage_gib: 32,
            overlay_gib: 10,
            engine_share: Some(long_candidate_root.join("providers/hack-engine")),
            amd64_translation: false,
            project_shares: Vec::new(),
            network: NetworkIntent::Internet,
            exposed_sockets: vec![
                "/run/hb/00".to_owned(),
                "/run/hb/01".to_owned(),
                "/run/hack-local/bridge-00.sock".to_owned(),
            ],
            mounted_sockets: vec![(
                short_home.join("dependency-00.sock"),
                "/run/hd/00".to_owned(),
            )],
        };

        let args = build_create_arguments(
            &long_candidate_root.join("run/smolvm/hack-vmm"),
            &long_candidate_root.join("run/smolvm/rootfs"),
            &socket_data_dir,
            &disk_data_dir,
            &owner.machine,
            &owner.token,
            Some(&long_candidate_root.join("providers/hack-vmm/bin/hack-vm-agent")),
            &spec,
        )
        .expect("create arguments should succeed on long candidate root");

        // Extract --data-dir and every host socket path from --expose-socket / --mount-socket.
        let data_dir_idx = args
            .iter()
            .position(|a| a == "--data-dir")
            .expect("--data-dir present");
        let passed_data_dir = PathBuf::from(&args[data_dir_idx + 1]);
        assert_eq!(passed_data_dir, socket_data_dir);
        for sock_name in ["agent.sock", "control.sock", "docker.sock"] {
            let len = passed_data_dir.join(sock_name).as_os_str().len();
            assert!(
                len <= MAX_UNIX_SOCKET_PATH_BYTES,
                "{sock_name} length {len} exceeds {MAX_UNIX_SOCKET_PATH_BYTES}"
            );
        }

        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            if arg == "--expose-socket" {
                let value = iter.next().expect("expose value");
                let (_guest, host) = value
                    .split_once(':')
                    .expect("exposed socket must bind explicit short host path");
                assert!(
                    host.len() <= MAX_UNIX_SOCKET_PATH_BYTES,
                    "exposed host socket '{host}' ({} bytes) exceeds {MAX_UNIX_SOCKET_PATH_BYTES}",
                    host.len()
                );
            } else if arg == "--mount-socket" {
                let value = iter.next().expect("mount value");
                let (host, _guest) = value.split_once(':').expect("mount host:guest");
                assert!(
                    host.len() <= MAX_UNIX_SOCKET_PATH_BYTES,
                    "mounted host socket '{host}' ({} bytes) exceeds {MAX_UNIX_SOCKET_PATH_BYTES}",
                    host.len()
                );
            }
        }
    }

    #[test]
    fn provider_binary_for_owner_preserves_legacy_smolvm_bin_under_state_root_for_upgrade() {
        let checkout = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "hack-pool-backend-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            crate::next_test_scratch()
        ));
        fs::create_dir(&checkout).unwrap();
        let candidate = Candidate::discover(&checkout).unwrap();

        let base_owner = |process: serde_json::Value| -> Owner {
            serde_json::from_value(json!({
                "version": 1,
                "checkout": "/fixture",
                "token": "fixture",
                "machine": "owned-pool",
                "short_home": "/private/tmp/hkl-fixture",
                "created": true,
                "phase": "stopped",
                "process": process,
                "storage": null,
                "overlay": null,
                "guest_boot_id": null,
                "daemon_pid": null,
                "daemon_start": null,
                "rootfs_digest": null
            }))
            .unwrap()
        };

        // 1. Pre-upgrade running smolvm-bin inside state_root preserves its executable path for clean stop.
        let legacy_path = candidate
            .state_root
            .join("providers/smolvm-1.35.4-darwin-arm64/smolvm-bin");
        let running_smolvm = base_owner(json!({
            "pid": 12345,
            "start_micros": 99999,
            "uid": 501,
            "executable": legacy_path
        }));
        assert_eq!(
            pool_backend_kind(&candidate, &running_smolvm).unwrap(),
            VmBackendKind::HackVmm
        );
        assert_eq!(
            provider_binary_for_owner(&candidate, &running_smolvm),
            legacy_path
        );

        // 2. Ambient smolvm-bin outside state_root is never trusted.
        let ambient_smolvm = base_owner(json!({
            "pid": 12346,
            "start_micros": 99999,
            "uid": 501,
            "executable": "/tmp/untrusted/smolvm-bin"
        }));
        assert!(provider_binary_for_owner(&candidate, &ambient_smolvm).ends_with("hack-vmm"));

        // 3. Running hack-vmm or stopped owner resolves to hack-vmm.
        let stopped_owner = base_owner(serde_json::Value::Null);
        assert_eq!(
            pool_backend_kind(&candidate, &stopped_owner).unwrap(),
            VmBackendKind::HackVmm
        );
        assert!(provider_binary_for_owner(&candidate, &stopped_owner).ends_with("hack-vmm"));

        fs::remove_dir_all(&checkout).unwrap();
    }

    #[test]
    fn hack_vmm_command_forwards_reclamation_and_strict_egress_env() {
        let candidate = Candidate::discover(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        let mut owner: Owner = serde_json::from_value(json!({
            "version": 1, "checkout": "/fixture", "token": "fixture", "machine": "fixture",
            "short_home": "/fixture", "created": true, "phase": "stopped", "process": null,
            "storage": null, "overlay": null, "guest_boot_id": null,
            "daemon_pid": null, "daemon_start": null, "rootfs_digest": null
        }))
        .unwrap();

        for intent in [
            NetworkIntent::Isolated,
            NetworkIntent::HostGateway,
            NetworkIntent::Internet,
            NetworkIntent::approved_hosts(vec!["registry.example.com".into()]).unwrap(),
        ] {
            let strict = matches!(
                &intent,
                NetworkIntent::ApprovedHosts { .. } | NetworkIntent::Internet
            );
            owner.network = intent;
            let cmd = build_command(
                &candidate,
                &owner,
                Path::new("/tmp/hack-vmm"),
                Some(Path::new("/tmp/lib/libkrun.dylib")),
            );
            let env: std::collections::BTreeMap<_, _> = cmd.get_envs().collect();
            assert_eq!(
                env.get(std::ffi::OsStr::new("SMOLVM_EGRESS_FLOOR"))
                    .copied()
                    .flatten(),
                strict.then_some(std::ffi::OsStr::new("strict"))
            );
        }

        for policy in [
            state::ReclamationPolicy::default(),
            state::ReclamationPolicy {
                enabled: false,
                idle_minutes: None,
            },
            state::ReclamationPolicy {
                enabled: true,
                idle_minutes: Some(5),
            },
        ] {
            owner.reclamation = Some(policy);
            let cmd = build_command(&candidate, &owner, Path::new("/tmp/hack-vmm"), None);
            let env: std::collections::BTreeMap<_, _> = cmd.get_envs().collect();
            assert_eq!(
                env[std::ffi::OsStr::new("SMOLVM_BALLOON_RECLAIM")],
                Some(std::ffi::OsStr::new(if policy.enabled { "1" } else { "0" }))
            );
            assert_eq!(
                env[std::ffi::OsStr::new("SMOLVM_IDLE_RECLAIM")],
                Some(std::ffi::OsStr::new("0"))
            );
            assert!(
                !env.contains_key(std::ffi::OsStr::new(
                    crate::provider::hot_reload::PROVIDER_SKIP_SWITCH
                )),
                "skip override must be absent when owner.hot_reload_skip is None"
            );
        }

        owner.hot_reload_skip = Some("/build,target,!apps/web/dist".into());
        let cmd = build_command(&candidate, &owner, Path::new("/tmp/hack-vmm"), None);
        let env: std::collections::BTreeMap<_, _> = cmd.get_envs().collect();
        assert_eq!(
            env.get(std::ffi::OsStr::new(
                crate::provider::hot_reload::PROVIDER_SKIP_SWITCH
            ))
            .copied()
            .flatten(),
            Some(std::ffi::OsStr::new("/build,target,!apps/web/dist"))
        );
    }

    #[test]
    fn expand_zst_sparse_atomic_coalesces_holes_and_preserves_exact_content() {
        use ruzstd::encoding::{CompressionLevel, compress_to_vec};
        use std::os::unix::fs::MetadataExt;

        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "hack-zst-sparse-{}-{}",
            std::process::id(),
            crate::next_test_scratch()
        ));
        fs::create_dir_all(&dir).unwrap();

        // Span > 2 MiB (multiple DECOMPRESS_BUFFER_BYTES buffers) with:
        // - leading zero hole across buffer 0
        // - non-zero run spanning across a 1 MiB buffer boundary
        // - huge middle zero hole spanning across buffer 1 -> buffer 2
        // - trailing non-4KiB-aligned tail with non-zero bytes
        let total_len = 2 * DECOMPRESS_BUFFER_BYTES + 6000;
        let mut raw = vec![0_u8; total_len];
        raw[SPARSE_BLOCK_BYTES * 3..SPARSE_BLOCK_BYTES * 3 + 128].fill(0xA5);
        // Span the 1 MiB boundary cleanly
        raw[DECOMPRESS_BUFFER_BYTES - SPARSE_BLOCK_BYTES..DECOMPRESS_BUFFER_BYTES + 512].fill(0x5C);
        // Non-zero tail in partial final page
        raw[total_len - 17..total_len].copy_from_slice(b"sparse-tail-bytes");

        let compressed = compress_to_vec(raw.as_slice(), CompressionLevel::Fastest);
        let zst_path = dir.join("disk-template.ext4.zst");
        let ext4_path = dir.join("disk-template.ext4");
        fs::write(&zst_path, &compressed).unwrap();

        // ruzstd::encoding::compress_to_vec omits Frame_Content_Size in the header.
        assert_eq!(zst_frame_content_size(&zst_path), None);

        // Verify zst_frame_content_size reads an explicit RFC 8878 8-byte Frame_Content_Size header.
        let header_zst = dir.join("with-fcs.ext4.zst");
        let mut frame_with_fcs = Vec::with_capacity(16);
        frame_with_fcs.extend_from_slice(&[0x28, 0xB5, 0x2F, 0xFD]); // Zstd magic
        frame_with_fcs.push(0xE0); // FCS_Field_Size=3 (8 bytes), Single_Segment_Flag=1
        frame_with_fcs.extend_from_slice(&(total_len as u64).to_le_bytes());
        frame_with_fcs.extend_from_slice(&[0x01, 0x00, 0x00]); // empty last raw block
        fs::write(&header_zst, &frame_with_fcs).unwrap();
        assert_eq!(zst_frame_content_size(&header_zst), Some(total_len as u64));

        expand_zst_sparse_atomic(&zst_path, &ext4_path).unwrap();

        let meta = fs::metadata(&ext4_path).unwrap();
        assert_eq!(meta.len(), total_len as u64);
        assert_eq!(meta.mode() & 0o777, 0o600);
        let actual = fs::read(&ext4_path).unwrap();
        assert_eq!(actual, raw);

        // Verify SparseWriter coalesces thousands of contiguous zero 4 KiB pages into a
        // single seek() per non-zero run AND creates an actually sparse file on APFS
        // (APFS eagerly materializes holes smaller than ~16 MiB).
        let big_sparse_path = dir.join("big-sparse.raw");
        let big_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&big_sparse_path)
            .unwrap();
        let mut writer = SparseWriter::new(big_file);
        let zero_meg = vec![0_u8; DECOMPRESS_BUFFER_BYTES];
        let mut data_meg = vec![0_u8; DECOMPRESS_BUFFER_BYTES];
        data_meg[..64].fill(0xAB);
        // 18 MiB leading hole -> 1 MiB chunk with 1 non-zero page -> 18 MiB middle hole -> 1 non-zero page
        for _ in 0..18 {
            writer.write_buffer(&zero_meg).unwrap();
        }
        writer.write_buffer(&data_meg).unwrap();
        for _ in 0..18 {
            writer.write_buffer(&zero_meg).unwrap();
        }
        writer
            .write_buffer(&data_meg[..SPARSE_BLOCK_BYTES])
            .unwrap();
        // 9,216+ contiguous zero pages collapsed into just 2 seek() syscalls!
        assert_eq!(writer.seeks, 2);
        writer.finish().unwrap();
        let big_meta = fs::metadata(&big_sparse_path).unwrap();
        let expected_big_len = (37 * DECOMPRESS_BUFFER_BYTES + SPARSE_BLOCK_BYTES) as u64;
        assert_eq!(big_meta.len(), expected_big_len);
        assert!(
            big_meta.blocks() * 512 < 1024 * 1024,
            "expected sparse allocation (< 1 MiB), got {} allocated bytes for {} logical bytes",
            big_meta.blocks() * 512,
            expected_big_len
        );

        // Also test all-zero file (single trailing hole only).
        let zeros = vec![0_u8; DECOMPRESS_BUFFER_BYTES + 8192];
        let zero_zst = dir.join("zero.ext4.zst");
        let zero_ext4 = dir.join("zero.ext4");
        fs::write(
            &zero_zst,
            compress_to_vec(zeros.as_slice(), CompressionLevel::Fastest),
        )
        .unwrap();
        expand_zst_sparse_atomic(&zero_zst, &zero_ext4).unwrap();
        assert_eq!(fs::metadata(&zero_ext4).unwrap().len(), zeros.len() as u64);
        assert_eq!(fs::read(&zero_ext4).unwrap(), zeros);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn prepare_single_disk_skips_decompressing_template_larger_than_target() {
        use ruzstd::encoding::{CompressionLevel, compress_to_vec};

        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "hack-skip-template-{}-{}",
            std::process::id(),
            crate::next_test_scratch()
        ));
        let templates_dir = dir.join("templates");
        let disks_dir = dir.join("disks");
        fs::create_dir_all(&templates_dir).unwrap();
        fs::create_dir_all(&disks_dir).unwrap();

        // 1) Skip via explicit zstd Frame_Content_Size header (without pinned fallback).
        let mut fcs_template = Vec::with_capacity(16);
        fcs_template.extend_from_slice(&[0x28, 0xB5, 0x2F, 0xFD]);
        fcs_template.push(0xE0); // 8-byte Frame_Content_Size, single segment
        fcs_template.extend_from_slice(&(20_u64 * 1024 * 1024 * 1024).to_le_bytes());
        fcs_template.extend_from_slice(&[0x01, 0x00, 0x00]);
        fs::write(
            templates_dir.join("overlay-template.ext4.zst"),
            &fcs_template,
        )
        .unwrap();

        let overlay_raw = disks_dir.join("overlay.raw");
        let target_bytes = 64 * 1024;
        prepare_single_disk(
            &templates_dir,
            "overlay-template.ext4.zst",
            "overlay-template.ext4",
            &overlay_raw,
            target_bytes,
            None,
        )
        .unwrap();
        assert!(!templates_dir.join("overlay-template.ext4").exists());
        assert_eq!(fs::metadata(&overlay_raw).unwrap().len(), target_bytes);

        // 2) Skip via known_template_bytes fallback when zstd header omits Frame_Content_Size.
        let template_len = 2 * 1024 * 1024_u64;
        let template_raw = vec![0_u8; template_len as usize];
        let compressed = compress_to_vec(template_raw.as_slice(), CompressionLevel::Fastest);
        fs::write(templates_dir.join("storage-template.ext4.zst"), &compressed).unwrap();

        let raw_path = disks_dir.join("storage.raw");
        prepare_single_disk(
            &templates_dir,
            "storage-template.ext4.zst",
            "storage-template.ext4",
            &raw_path,
            target_bytes,
            Some(template_len),
        )
        .unwrap();

        // Expanded template must NOT have been decompressed, and raw disk must be exact size.
        assert!(!templates_dir.join("storage-template.ext4").exists());
        let meta = fs::metadata(&raw_path).unwrap();
        assert_eq!(meta.len(), target_bytes);
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);

        // 3) When target >= template size, template IS decompressed and materialized.
        let big_raw_path = disks_dir.join("big-storage.raw");
        let big_target = 3 * 1024 * 1024;
        prepare_single_disk(
            &templates_dir,
            "storage-template.ext4.zst",
            "storage-template.ext4",
            &big_raw_path,
            big_target,
            Some(template_len),
        )
        .unwrap();
        assert!(templates_dir.join("storage-template.ext4").exists());
        assert_eq!(fs::metadata(&big_raw_path).unwrap().len(), big_target);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn delete_forced_handles_missing_machine_json_with_empty_nonempty_and_symlink_dirs() {
        use std::os::unix::fs::symlink;

        let setup = |label: &str| {
            let dir = crate::private_test_root(
                &std::env::temp_dir().canonicalize().unwrap(),
                &format!("hack-delete-forced-{label}"),
            );
            let candidate = Candidate::discover(&dir).unwrap();
            let owner = Owner::create_with_project_share(
                &candidate,
                crate::provider::Profile::Development,
                None,
                NetworkIntent::Isolated,
                None,
                None,
            )
            .unwrap();
            let stub_vmm = candidate.state_root.join("providers/hack-vmm/bin/hack-vmm");
            fs::create_dir_all(stub_vmm.parent().unwrap()).unwrap();
            fs::write(&stub_vmm, b"#!/bin/sh\nexit 99\n").unwrap();
            fs::set_permissions(&stub_vmm, fs::Permissions::from_mode(0o700)).unwrap();
            let db_path = smolvm_database_path(&candidate);
            fs::create_dir_all(db_path.parent().unwrap()).unwrap();
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch("CREATE TABLE vms(name TEXT PRIMARY KEY, data BLOB NOT NULL)")
                .unwrap();
            conn.execute(
                "INSERT INTO vms VALUES (?1, ?2)",
                rusqlite::params![&owner.machine, b"{}".to_vec()],
            )
            .unwrap();
            drop(conn);
            (dir, candidate, owner)
        };

        // 1. Empty leftover machine_dir without machine.json is removed cleanly and legacy DB cleared.
        let (dir_empty, candidate_empty, owner_empty) = setup("empty");
        let empty_machine_dir = vmm_root(&candidate_empty)
            .join("machines")
            .join(&owner_empty.machine);
        fs::create_dir_all(&empty_machine_dir).unwrap();
        HackVmmCli::resolve(&candidate_empty, &owner_empty)
            .unwrap()
            .delete_forced()
            .unwrap();
        assert!(!empty_machine_dir.exists());
        assert!(
            !crate::provider::config_audit::machine_recorded(&candidate_empty, &owner_empty)
                .unwrap()
        );
        let _ = fs::remove_file(&owner_empty.short_home);
        let _ = fs::remove_dir_all(&dir_empty);

        // 2. Non-empty machine_dir without machine.json (e.g. leftover disk) refuses with
        //    `recovery_required` and an actionable way out without deleting disks or legacy DB.
        let (dir_disks, candidate_disks, owner_disks) = setup("disks");
        let disks_machine_dir = vmm_root(&candidate_disks)
            .join("machines")
            .join(&owner_disks.machine);
        fs::create_dir_all(&disks_machine_dir).unwrap();
        let disk_path = disks_machine_dir.join("storage.raw");
        fs::write(&disk_path, b"disk-bytes").unwrap();
        let err = HackVmmCli::resolve(&candidate_disks, &owner_disks)
            .unwrap()
            .delete_forced()
            .unwrap_err();
        assert_eq!(err.code, "recovery_required");
        assert!(err.message.contains("machine.json"), "{}", err.message);
        assert!(
            err.message.contains("run/smolvm/hack-vmm/machines/"),
            "{}",
            err.message
        );
        assert_eq!(fs::read(&disk_path).unwrap(), b"disk-bytes");
        assert!(
            crate::provider::config_audit::machine_recorded(&candidate_disks, &owner_disks)
                .unwrap()
        );
        let _ = fs::remove_file(&owner_disks.short_home);
        let _ = fs::remove_dir_all(&dir_disks);

        // 3. Symlink machine_dir without machine.json refuses with `provider_config_invalid`
        //    without touching the target directory.
        let (dir_sym, candidate_sym, owner_sym) = setup("symlink");
        let target_dir = dir_sym.join("external-target");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(target_dir.join("keep.txt"), b"keep").unwrap();
        let sym_machine_dir = vmm_root(&candidate_sym)
            .join("machines")
            .join(&owner_sym.machine);
        fs::create_dir_all(sym_machine_dir.parent().unwrap()).unwrap();
        symlink(&target_dir, &sym_machine_dir).unwrap();
        let err = HackVmmCli::resolve(&candidate_sym, &owner_sym)
            .unwrap()
            .delete_forced()
            .unwrap_err();
        assert_eq!(err.code, "provider_config_invalid");
        assert_eq!(fs::read(target_dir.join("keep.txt")).unwrap(), b"keep");
        let _ = fs::remove_file(&owner_sym.short_home);
        let _ = fs::remove_dir_all(&dir_sym);
    }
}
