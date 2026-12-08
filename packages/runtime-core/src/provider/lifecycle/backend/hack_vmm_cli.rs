//! Hack-owned `hack-vmm` machine CLI transport implementing the lifecycle `VmBackend` trait.
//!
//! Replaces third-party `smolvm-bin` with Hack's dedicated `hack-vmm` binary carrying
//! `com.apple.security.hypervisor` (macOS) or `/dev/kvm` (Linux). Admission, leases,
//! durable intent, identity checks, and crash recovery remain owned by `lifecycle`.

use super::smolvm_cli::{SmolvmCli, root as pool_root};
use super::{FreshCreate, MachineSpec, StartPermit, VmBackend};
use crate::provider::vm_backend::{HackVmmBackend, VmBackendKind};
use crate::provider::{NetworkIntent, artifact, process, state::Owner};
use crate::{Candidate, CandidateError};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MACHINE_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// Directory holding `hack-vmm` machine definitions and runtime state inside the pool.
pub(in crate::provider::lifecycle) fn vmm_root(candidate: &Candidate) -> PathBuf {
    pool_root(candidate).join("hack-vmm")
}

/// Deterministic provider binary path for read-only identity inspection without failing when
/// `hack-vmm` has not been installed into a test candidate root yet.
pub(in crate::provider::lifecycle) fn active_provider_binary_path(
    candidate: &Candidate,
) -> PathBuf {
    match VmBackendKind::from_environment() {
        Ok(VmBackendKind::SmolVm) => super::smolvm_cli::binary(candidate),
        Ok(VmBackendKind::HackVmm) => HackVmmBackend::resolve(candidate)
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
        Err(_) => candidate.state_root.join("providers/hack-vmm/bin/hack-vmm"),
    }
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

impl VmBackend for HackVmmCli<'_> {
    fn create(&self, spec: &MachineSpec, _fresh: FreshCreate) -> Result<(), CandidateError> {
        let data_dir = self.owner.real_data_dir(self.candidate)?;
        let agent_bin = resolve_agent_binary(self.candidate, self.backend.binary());
        let args = build_create_arguments(
            &vmm_root(self.candidate),
            &pool_root(self.candidate).join("rootfs"),
            &data_dir,
            &self.owner.machine,
            &self.owner.token,
            agent_bin.as_deref(),
            spec,
        )?;
        self.invoke(&args).map(drop)
    }

    fn start(&self, _permit: StartPermit) -> Result<(), CandidateError> {
        let mut args = vec![
            "machine".to_owned(),
            "start".to_owned(),
            "--root".to_owned(),
            vmm_root(self.candidate).display().to_string(),
            "--name".to_owned(),
            self.owner.machine.clone(),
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
        match VmBackendKind::from_environment()? {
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

pub(in crate::provider::lifecycle) fn build_create_arguments(
    vmm_root_dir: &Path,
    rootfs_dir: &Path,
    data_dir: &Path,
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
        data_dir.display().to_string(),
        "--cpus".to_owned(),
        spec.cpus.to_string(),
        "--mem".to_owned(),
        spec.memory_mib.to_string(),
        "--storage-gib".to_owned(),
        spec.storage_gib.to_string(),
        "--overlay-gib".to_owned(),
        spec.overlay_gib.to_string(),
        "--storage-disk".to_owned(),
        data_dir.join("storage.raw").display().to_string(),
        "--overlay-disk".to_owned(),
        data_dir.join("overlay.raw").display().to_string(),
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
            data_dir.join("docker.sock").display()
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
        args.push("--expose-socket".to_owned());
        args.push(guest_sock.clone());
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
            exposed_sockets: vec!["/run/hb/s0.sock".to_owned()],
            mounted_sockets: vec![(PathBuf::from("/tmp/dep.sock"), "/run/hb/d0.sock".to_owned())],
        };
        let args = build_create_arguments(
            Path::new("/tmp/pool/hack-vmm"),
            Path::new("/tmp/pool/rootfs"),
            Path::new("/tmp/pool/data"),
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
        assert!(
            args.contains(&"/run/hack-local/docker.sock:/tmp/pool/data/docker.sock".to_owned())
        );
        assert!(args.contains(&"approved-hosts".to_owned()));
        assert!(args.contains(&"registry-1.docker.io".to_owned()));
        assert!(args.contains(&"/tmp/dep.sock:/run/hb/d0.sock".to_owned()));
        assert!(args.contains(&"/tmp/bin/hack-vm-agent".to_owned()));
    }
}
