//! Hack-owned `hack-vmm` machine CLI transport implementing the lifecycle `VmBackend` trait.
//!
//! Replaces third-party `smolvm-bin` with Hack's dedicated `hack-vmm` binary carrying
//! `com.apple.security.hypervisor` (macOS) or `/dev/kvm` (Linux). Admission, leases,
//! durable intent, identity checks, and crash recovery remain owned by `lifecycle`.

use super::smolvm_cli::{SmolvmCli, root as pool_root};
use super::{FreshCreate, MachineSpec, StartPermit, VmBackend};
use crate::provider::vm_backend::{HackVmmBackend, VmBackendKind};
use crate::provider::{NetworkIntent, artifact, identity, process, state, state::Owner};
use crate::{Candidate, CandidateError};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MACHINE_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
const SPARSE_BLOCK_BYTES: usize = 4096;

/// Directory holding `hack-vmm` machine definitions and runtime state inside the pool.
pub(in crate::provider::lifecycle) fn vmm_root(candidate: &Candidate) -> PathBuf {
    pool_root(candidate).join("hack-vmm")
}

/// Path to legacy SmolVM's SQLite database inside the pool's private `$HOME`.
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

/// Determine which VM backend owns an existing pool, falling back to the environment
/// default only for a fresh pool with no running process or persisted machine record.
///
/// Order of precedence:
/// 1. Recorded running process executable (`smolvm-bin` vs `hack-vmm`).
/// 2. Persisted `hack-vmm` machine definition (`run/smolvm/hack-vmm/machines/<machine>/machine.json`).
/// 3. Persisted legacy SmolVM database (`smolvm.db`).
/// 4. Environment / default backend (`VmBackendKind::from_environment()`).
pub(in crate::provider) fn pool_backend_kind(
    candidate: &Candidate,
    owner: &Owner,
) -> Result<VmBackendKind, CandidateError> {
    if let Some(proc_id) = &owner.process {
        match proc_id
            .executable
            .file_name()
            .and_then(|name| name.to_str())
        {
            Some("smolvm-bin") => return Ok(VmBackendKind::SmolVm),
            Some("hack-vmm") => return Ok(VmBackendKind::HackVmm),
            _ => {}
        }
    }
    let hack_vmm_record = vmm_root(candidate)
        .join("machines")
        .join(&owner.machine)
        .join("machine.json");
    if hack_vmm_record.exists() {
        return Ok(VmBackendKind::HackVmm);
    }
    if smolvm_database_path(candidate).exists() {
        return Ok(VmBackendKind::SmolVm);
    }
    VmBackendKind::from_environment()
}

/// Resolve the provider binary path for a specific [`VmBackendKind`].
pub(in crate::provider::lifecycle) fn provider_binary_for_kind(
    candidate: &Candidate,
    kind: VmBackendKind,
) -> PathBuf {
    match kind {
        VmBackendKind::SmolVm => super::smolvm_cli::binary(candidate),
        VmBackendKind::HackVmm => HackVmmBackend::resolve(candidate)
            .map(|b| b.binary().to_path_buf())
            .unwrap_or_else(|_| {
                let default_vmm = candidate.state_root.join("providers/hack-vmm/bin/hack-vmm");
                if default_vmm.exists() {
                    default_vmm
                } else {
                    let legacy = super::smolvm_cli::binary(candidate);
                    if legacy.exists() { legacy } else { default_vmm }
                }
            }),
    }
}

/// Resolve the expected provider binary path for an existing pool `owner`.
pub(in crate::provider) fn provider_binary_for_owner(
    candidate: &Candidate,
    owner: &Owner,
) -> PathBuf {
    match pool_backend_kind(candidate, owner) {
        Ok(kind) => provider_binary_for_kind(candidate, kind),
        Err(_) => active_provider_binary_path(candidate),
    }
}

/// Deterministic provider binary path for read-only identity inspection when no `Owner`
/// has been loaded yet, without failing when `hack-vmm` has not been installed into a test
/// candidate root.
pub(in crate::provider::lifecycle) fn active_provider_binary_path(
    candidate: &Candidate,
) -> PathBuf {
    match VmBackendKind::from_environment() {
        Ok(kind) => provider_binary_for_kind(candidate, kind),
        Err(_) => candidate.state_root.join("providers/hack-vmm/bin/hack-vmm"),
    }
}

/// Return true if either the active `hack-vmm` binary or the legacy `smolvm-bin` binary
/// for this candidate is currently running.
pub(in crate::provider::lifecycle) fn any_provider_executable_running(
    candidate: &Candidate,
) -> Result<bool, CandidateError> {
    let active = active_provider_binary_path(candidate);
    if identity::executable_running(&active)? {
        return Ok(true);
    }
    let legacy = super::smolvm_cli::binary(candidate);
    if legacy != active && identity::executable_running(&legacy)? {
        return Ok(true);
    }
    Ok(false)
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
    candidates.push(artifact::root(candidate).join("bin/hack-vm-agent"));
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

    fn invoke(&self, arguments: &[String]) -> Result<String, CandidateError> {
        let mut command = process::clean_command(self.backend.binary());
        command
            .env("HOME", &self.owner.short_home)
            .env("TMPDIR", pool_root(self.candidate).join("tmp"));
        if let Some(libkrun) = self.backend.libkrun_path() {
            if let Some(parent) = libkrun.parent() {
                #[cfg(target_os = "macos")]
                command.env("DYLD_LIBRARY_PATH", parent);
                #[cfg(not(target_os = "macos"))]
                command.env("LD_LIBRARY_PATH", parent);
            }
        }
        if crate::provider::hot_reload::Choice::off(self.owner.hot_reload) {
            command.env("HACK_VMM_NO_HOT_RELOAD", "1");
        }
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

/// Ensure `storage.raw` and `overlay.raw` exist in `owner.real_data_dir(candidate)` with
/// the exact profile byte lengths before launching `hack-vmm machine start`.
///
/// - If both raw disks already exist (e.g. restart of an adopted pool), leaves them untouched.
/// - Otherwise ensures `$HOME/.smolvm/{storage,overlay}-template.ext4` are expanded from
///   the verified `*.ext4.zst` inputs (preserving any already-activated prepared-base
///   templates) and clones/copies them to `storage.raw` / `overlay.raw` at profile size.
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

    let targets = [
        (
            "storage-template.ext4.zst",
            "storage-template.ext4",
            &storage_raw,
            owner.profile.storage_gib(),
        ),
        (
            "overlay-template.ext4.zst",
            "overlay-template.ext4",
            &overlay_raw,
            owner.profile.overlay_gib(),
        ),
    ];

    for (compressed_name, expanded_name, raw_path, target_gib) in targets {
        let expanded_path = templates_dir.join(expanded_name);
        if !expanded_path.try_exists().map_err(state::io)? {
            let compressed_path = templates_dir.join(compressed_name);
            if !compressed_path.try_exists().map_err(state::io)? {
                return Err(CandidateError::new(
                    "disk_template_missing",
                    format!(
                        "Compressed disk template {compressed_name} is missing; cannot prepare VM disks."
                    ),
                ));
            }
            expand_zst_sparse_atomic(&compressed_path, &expanded_path)?;
        }

        if !raw_path.try_exists().map_err(state::io)? {
            let target_bytes = u64::from(target_gib) * 1024 * 1024 * 1024;
            materialize_disk_from_template(&expanded_path, raw_path, target_bytes)?;
        }
    }
    Ok(())
}

/// Atomically decompress a `.zst` ext4 template into a sparse `0o600` file, skipping all-zero
/// 4 KiB blocks so disk usage stays minimal while preserving exact logical content and length.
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
        let input = File::open(source).map_err(state::io)?;
        let mut decoder = ruzstd::decoding::StreamingDecoder::new(input).map_err(|error| {
            CandidateError::new(
                "disk_template_untrusted",
                format!("Failed to decode compressed disk template {file_name}: {error}"),
            )
        })?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .map_err(state::io)?;

        let mut buf = [0_u8; SPARSE_BLOCK_BYTES];
        let mut filled = 0_usize;
        let mut logical_len = 0_u64;
        loop {
            let read = decoder.read(&mut buf[filled..]).map_err(|error| {
                CandidateError::new(
                    "disk_template_untrusted",
                    format!("Failed while decompressing disk template {file_name}: {error}"),
                )
            })?;
            if read == 0 {
                if filled > 0 {
                    write_sparse_chunk(&mut output, &buf[..filled], logical_len)?;
                    logical_len += filled as u64;
                }
                break;
            }
            filled += read;
            if filled == buf.len() {
                write_sparse_chunk(&mut output, &buf, logical_len)?;
                logical_len += buf.len() as u64;
                filled = 0;
            }
        }
        output.set_len(logical_len).map_err(state::io)?;
        output.sync_all().map_err(state::io)?;
        drop(output);
        fs::rename(&temp, destination).map_err(state::io)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn write_sparse_chunk(output: &mut File, chunk: &[u8], offset: u64) -> Result<(), CandidateError> {
    if chunk.iter().any(|&byte| byte != 0) {
        output.seek(SeekFrom::Start(offset)).map_err(state::io)?;
        output.write_all(chunk).map_err(state::io)?;
    }
    Ok(())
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
        let template_len = fs::metadata(template).map_err(state::io)?.len();
        if target_bytes < template_len {
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)
                .map_err(state::io)?;
            file.set_len(target_bytes).map_err(state::io)?;
            file.sync_all().map_err(state::io)?;
        } else {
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
        }
        fs::rename(&temp, destination).map_err(state::io)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn sparse_copy_file(source: &Path, destination: &Path) -> Result<(), CandidateError> {
    let mut input = File::open(source).map_err(state::io)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(destination)
        .map_err(state::io)?;
    let mut buf = [0_u8; SPARSE_BLOCK_BYTES];
    let mut offset = 0_u64;
    loop {
        let read = input.read(&mut buf).map_err(state::io)?;
        if read == 0 {
            break;
        }
        write_sparse_chunk(&mut output, &buf[..read], offset)?;
        offset += read as u64;
    }
    output.set_len(offset).map_err(state::io)?;
    output.sync_all().map_err(state::io)?;
    Ok(())
}

impl VmBackend for HackVmmCli<'_> {
    fn create(&self, spec: &MachineSpec, _fresh: FreshCreate) -> Result<(), CandidateError> {
        let socket_data_dir = self.owner.data_dir();
        let disk_data_dir = self.owner.real_data_dir(self.candidate)?;
        let agent_bin = resolve_agent_binary(self.candidate, self.backend.binary());
        let args = build_create_arguments(
            &vmm_root(self.candidate),
            &pool_root(self.candidate).join("rootfs"),
            &socket_data_dir,
            &disk_data_dir,
            &self.owner.machine,
            &self.owner.token,
            agent_bin.as_deref(),
            spec,
        )?;
        self.invoke(&args).map(drop)
    }

    fn start(&self, _permit: StartPermit) -> Result<(), CandidateError> {
        prepare_machine_disks(self.candidate, self.owner)?;
        let mut args = vec![
            "machine".to_owned(),
            "start".to_owned(),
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
        self.invoke(&args).map(drop)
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

/// Dispatches lifecycle VM effects to either `HackVmmCli` or legacy `SmolvmCli`.
pub(in crate::provider::lifecycle) enum SelectedLifecycleBackend<'a> {
    HackVmm(HackVmmCli<'a>),
    SmolVm(SmolvmCli<'a>),
}

impl<'a> SelectedLifecycleBackend<'a> {
    pub(in crate::provider::lifecycle) fn resolve(
        candidate: &'a Candidate,
        owner: &'a Owner,
    ) -> Result<Self, CandidateError> {
        match pool_backend_kind(candidate, owner)? {
            VmBackendKind::HackVmm => Ok(Self::HackVmm(HackVmmCli::resolve(candidate, owner)?)),
            VmBackendKind::SmolVm => Ok(Self::SmolVm(SmolvmCli::new(candidate, owner))),
        }
    }
}

impl VmBackend for SelectedLifecycleBackend<'_> {
    fn create(&self, spec: &MachineSpec, fresh: FreshCreate) -> Result<(), CandidateError> {
        match self {
            Self::HackVmm(vmm) => vmm.create(spec, fresh),
            Self::SmolVm(smol) => smol.create(spec, fresh),
        }
    }

    fn start(&self, permit: StartPermit) -> Result<(), CandidateError> {
        match self {
            Self::HackVmm(vmm) => vmm.start(permit),
            Self::SmolVm(smol) => smol.start(permit),
        }
    }

    fn stop(&self) -> Result<(), CandidateError> {
        match self {
            Self::HackVmm(vmm) => vmm.stop(),
            Self::SmolVm(smol) => smol.stop(),
        }
    }

    fn delete_forced(&self) -> Result<(), CandidateError> {
        match self {
            Self::HackVmm(vmm) => vmm.delete_forced(),
            Self::SmolVm(smol) => smol.delete_forced(),
        }
    }

    fn enable_translation(&self) -> Result<(), CandidateError> {
        match self {
            Self::HackVmm(vmm) => vmm.enable_translation(),
            Self::SmolVm(smol) => smol.enable_translation(),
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
    fn pool_backend_kind_prefers_pool_owner_over_default_environment() {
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

        // 1. Running smolvm-bin process -> SmolVm regardless of default HackVmm.
        let running_smolvm = base_owner(json!({
            "pid": 12345,
            "start_micros": 99999,
            "uid": 501,
            "executable": "/tmp/providers/smolvm-1.35.4-darwin-arm64/smolvm-bin"
        }));
        assert_eq!(
            pool_backend_kind(&candidate, &running_smolvm).unwrap(),
            VmBackendKind::SmolVm
        );
        assert!(provider_binary_for_owner(&candidate, &running_smolvm).ends_with("smolvm-bin"));

        // 2. Running hack-vmm process -> HackVmm.
        let running_vmm = base_owner(json!({
            "pid": 12346,
            "start_micros": 99999,
            "uid": 501,
            "executable": "/tmp/providers/hack-vmm/bin/hack-vmm"
        }));
        assert_eq!(
            pool_backend_kind(&candidate, &running_vmm).unwrap(),
            VmBackendKind::HackVmm
        );

        // 3. Stopped pool with persisted smolvm.db -> SmolVm.
        let stopped_owner = base_owner(serde_json::Value::Null);
        let db_path = smolvm_database_path(&candidate);
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        fs::write(&db_path, b"sqlite-placeholder").unwrap();
        assert_eq!(
            pool_backend_kind(&candidate, &stopped_owner).unwrap(),
            VmBackendKind::SmolVm
        );
        assert!(provider_binary_for_owner(&candidate, &stopped_owner).ends_with("smolvm-bin"));

        // 4. Persisted hack-vmm machine.json -> HackVmm.
        let vmm_machine_json = vmm_root(&candidate).join("machines/owned-pool/machine.json");
        fs::create_dir_all(vmm_machine_json.parent().unwrap()).unwrap();
        fs::write(&vmm_machine_json, b"{}").unwrap();
        assert_eq!(
            pool_backend_kind(&candidate, &stopped_owner).unwrap(),
            VmBackendKind::HackVmm
        );

        fs::remove_dir_all(&checkout).unwrap();
    }
}
