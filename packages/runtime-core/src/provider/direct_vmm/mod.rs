//! Direct zero-`dockerd` per-project EROFS + `CAP_CONTAINER` microVM engine.
//!
//! Runs eligible OCI Compose stacks directly inside a dedicated per-project `hack-vmm`
//! microVM (`~85 ms` cold boot, `~100 MiB` `phys_footprint`, `0 MiB` immediately on `down`,
//! `~11 ms` `exec`, `~1.7 ms` freeze / `~0.1 ms` thaw) using content-addressed EROFS layers
//! from `hack-image-store` and `AF_VSOCK` port forwarding into Hack's `.hack` HTTPS router.
//!
//! Workloads requiring BuildKit / image builds remain transparently routed through Hack's
//! `hack-vmm` pool backend (still zero `smolvm`).

pub mod image_ingest;
pub mod stack_plan;

use crate::provider::process;
use crate::provider::vm_backend::HackVmmBackend;
use crate::{Candidate, CandidateError};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use image_ingest::{ImageStoreCli, StackImagePlan};
pub use stack_plan::{
    DirectVmmEligibility, DirectVmmServiceSpec, DirectVmmStackManifest, PortForwardMapping,
    ServiceMountSpec, ShareMountSpec, classify_project_eligibility, compile_stack_manifest,
};

const STACK_CMD_TIMEOUT: Duration = Duration::from_secs(60);

/// State root for direct per-project `hack-vmm` EROFS stacks.
pub fn stacks_root(candidate: &Candidate) -> PathBuf {
    candidate.state_root.join("run/hack-vmm/stacks")
}

/// Validated state directory for a single project's direct `hack-vmm` microVM stack.
pub fn project_stack_dir(
    candidate: &Candidate,
    project_id: &str,
) -> Result<PathBuf, CandidateError> {
    validate_project_id(project_id)?;
    Ok(stacks_root(candidate).join(project_id))
}

fn validate_project_id(project_id: &str) -> Result<(), CandidateError> {
    if project_id.is_empty()
        || project_id.len() > 96
        || !project_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        || project_id.starts_with('.')
        || project_id.contains("..")
    {
        return Err(CandidateError::new(
            "invalid_direct_vmm_project",
            format!("Invalid direct-vmm project identifier '{project_id}'."),
        ));
    }
    Ok(())
}

/// Structured result returned by `hack-vmm stack up`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DirectStackUpReport {
    pub project_name: String,
    pub worker_pid: u32,
    pub boot_uuid: String,
    pub spawn_to_ready_ms: f64,
    pub services_started: Vec<String>,
    pub published_ports: Vec<PublishedPortBinding>,
    pub host_phys_footprint_kib: Option<u64>,
}

/// Active host loopback endpoint published via `AF_VSOCK` for a direct stack service.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PublishedPortBinding {
    pub service: String,
    pub host_port: u16,
    pub guest_port: u16,
    pub vsock_port: u32,
}

/// Structured result returned by `hack-vmm stack exec`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DirectStackExecReport {
    pub service: String,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub exec_us: u64,
}

/// Coordinator executing direct per-project EROFS stacks via `hack-vmm stack`.
#[derive(Debug, Clone)]
pub struct DirectVmmRuntime {
    vmm: HackVmmBackend,
    image_store: ImageStoreCli,
}

impl DirectVmmRuntime {
    /// Resolve `hack-vmm` and `hack-image-store` binaries from the candidate layout / env.
    pub fn resolve(candidate: &Candidate) -> Result<Self, CandidateError> {
        let vmm = HackVmmBackend::resolve(candidate)?;
        let image_store = ImageStoreCli::resolve(candidate, vmm.binary())?;
        Ok(Self { vmm, image_store })
    }

    /// Construct directly with explicit backends (for tests).
    pub fn from_parts(vmm: HackVmmBackend, image_store: ImageStoreCli) -> Self {
        Self { vmm, image_store }
    }

    pub fn image_store(&self) -> &ImageStoreCli {
        &self.image_store
    }

    pub fn vmm(&self) -> &HackVmmBackend {
        &self.vmm
    }

    /// Start a per-project direct EROFS `hack-vmm` stack from a compiled manifest.
    pub fn up(
        &self,
        candidate: &Candidate,
        project_id: &str,
        manifest: &DirectVmmStackManifest,
        timeout_ms: u64,
    ) -> Result<serde_json::Value, CandidateError> {
        let state_dir = project_stack_dir(candidate, project_id)?;
        std::fs::create_dir_all(&state_dir).map_err(|e| {
            CandidateError::new(
                "direct_vmm_state_io",
                format!("Failed creating stack state directory: {e}"),
            )
        })?;
        let manifest_path = state_dir.join("stack-request-manifest.json");
        let json_bytes = serde_json::to_vec_pretty(manifest).map_err(|e| {
            CandidateError::new(
                "direct_vmm_manifest_encode",
                format!("Failed encoding direct-vmm stack manifest: {e}"),
            )
        })?;
        write_atomic(&manifest_path, &json_bytes)?;
        // Clean up legacy world-readable `stack-manifest.json` written by earlier versions.
        let _ = std::fs::remove_file(state_dir.join("stack-manifest.json"));

        let mut args = vec![
            "stack".to_owned(),
            "up".to_owned(),
            "--state-dir".to_owned(),
            state_dir.display().to_string(),
            "--manifest".to_owned(),
            manifest_path.display().to_string(),
            "--timeout-ms".to_owned(),
            timeout_ms.to_string(),
            "--json".to_owned(),
        ];
        if let Some(libkrun) = self.vmm.libkrun_path() {
            args.push("--libkrun".to_owned());
            args.push(libkrun.display().to_string());
        }
        self.invoke_json(&args)
    }

    /// Query live services, memory telemetry, and host `phys_footprint` for a running direct stack.
    pub fn ps(
        &self,
        candidate: &Candidate,
        project_id: &str,
    ) -> Result<serde_json::Value, CandidateError> {
        let state_dir = project_stack_dir(candidate, project_id)?;
        self.invoke_json(&[
            "stack".to_owned(),
            "ps".to_owned(),
            "--state-dir".to_owned(),
            state_dir.display().to_string(),
            "--json".to_owned(),
        ])
    }

    /// Execute a command inside a running direct-vmm service container via `AF_VSOCK` `setns`.
    #[allow(clippy::too_many_arguments)]
    pub fn exec(
        &self,
        candidate: &Candidate,
        project_id: &str,
        service: &str,
        argv: &[String],
        workdir: Option<&str>,
        env: &[String],
        timeout_ms: u64,
    ) -> Result<serde_json::Value, CandidateError> {
        let state_dir = project_stack_dir(candidate, project_id)?;
        let mut args = vec![
            "stack".to_owned(),
            "exec".to_owned(),
            "--state-dir".to_owned(),
            state_dir.display().to_string(),
            "--service".to_owned(),
            service.to_owned(),
            "--timeout-ms".to_owned(),
            timeout_ms.to_string(),
            "--json".to_owned(),
        ];
        if let Some(dir) = workdir {
            args.push("--workdir".to_owned());
            args.push(dir.to_owned());
        }
        for kv in env {
            args.push("--env".to_owned());
            args.push(kv.clone());
        }
        args.push("--".to_owned());
        args.extend(argv.iter().cloned());
        self.invoke_json(&args)
    }

    /// Freeze (Sleep) all or one service in a running direct-vmm stack via cgroup v2.
    pub fn freeze(
        &self,
        candidate: &Candidate,
        project_id: &str,
        service: Option<&str>,
    ) -> Result<serde_json::Value, CandidateError> {
        let state_dir = project_stack_dir(candidate, project_id)?;
        let mut args = vec![
            "stack".to_owned(),
            "freeze".to_owned(),
            "--state-dir".to_owned(),
            state_dir.display().to_string(),
            "--json".to_owned(),
        ];
        if let Some(svc) = service {
            args.push("--service".to_owned());
            args.push(svc.to_owned());
        }
        self.invoke_json(&args)
    }

    /// Thaw (Wake) all or one service in a frozen direct-vmm stack via cgroup v2.
    pub fn thaw(
        &self,
        candidate: &Candidate,
        project_id: &str,
        service: Option<&str>,
    ) -> Result<serde_json::Value, CandidateError> {
        let state_dir = project_stack_dir(candidate, project_id)?;
        let mut args = vec![
            "stack".to_owned(),
            "thaw".to_owned(),
            "--state-dir".to_owned(),
            state_dir.display().to_string(),
            "--json".to_owned(),
        ];
        if let Some(svc) = service {
            args.push("--service".to_owned());
            args.push(svc.to_owned());
        }
        self.invoke_json(&args)
    }

    /// Restart one or all services in-place inside a running direct-vmm microVM without rebooting.
    pub fn restart(
        &self,
        candidate: &Candidate,
        project_id: &str,
        service: Option<&str>,
        timeout_ms: u64,
    ) -> Result<serde_json::Value, CandidateError> {
        let state_dir = project_stack_dir(candidate, project_id)?;
        let mut args = vec![
            "stack".to_owned(),
            "restart".to_owned(),
            "--state-dir".to_owned(),
            state_dir.display().to_string(),
            "--timeout-ms".to_owned(),
            timeout_ms.to_string(),
            "--json".to_owned(),
        ];
        if let Some(svc) = service {
            args.push("--service".to_owned());
            args.push(svc.to_owned());
        }
        self.invoke_json(&args)
    }

    /// Stop all services and shut down the per-project microVM cleanly (returning host RAM to 0 MiB).
    pub fn down(
        &self,
        candidate: &Candidate,
        project_id: &str,
        timeout_ms: u64,
    ) -> Result<serde_json::Value, CandidateError> {
        let state_dir = project_stack_dir(candidate, project_id)?;
        self.invoke_json(&[
            "stack".to_owned(),
            "down".to_owned(),
            "--state-dir".to_owned(),
            state_dir.display().to_string(),
            "--timeout-ms".to_owned(),
            timeout_ms.to_string(),
            "--json".to_owned(),
        ])
    }

    fn invoke_json(&self, args: &[String]) -> Result<serde_json::Value, CandidateError> {
        let mut cmd = process::clean_command(self.vmm.binary());
        if let Some(libkrun) = self.vmm.libkrun_path() {
            if let Some(parent) = libkrun.parent() {
                #[cfg(target_os = "macos")]
                cmd.env("DYLD_LIBRARY_PATH", parent);
                #[cfg(not(target_os = "macos"))]
                cmd.env("LD_LIBRARY_PATH", parent);
            }
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = process::capture(cmd.args(&arg_refs), STACK_CMD_TIMEOUT)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr[..output.stderr.len().min(8192)]);
            return Err(CandidateError::new(
                "direct_vmm_command_failed",
                format!(
                    "hack-vmm stack command exited {}: {}",
                    output.status,
                    stderr.trim()
                ),
            ));
        }
        serde_json::from_slice(&output.stdout).map_err(|e| {
            CandidateError::new(
                "direct_vmm_protocol",
                format!("Invalid JSON output from hack-vmm stack: {e}"),
            )
        })
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), CandidateError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)
        .map_err(|e| {
            CandidateError::new(
                "direct_vmm_state_io",
                format!("Failed creating temp manifest {}: {e}", tmp.display()),
            )
        })?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(CandidateError::new(
            "direct_vmm_state_io",
            format!("Failed writing temp manifest {}: {e}", tmp.display()),
        ));
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        CandidateError::new(
            "direct_vmm_state_io",
            format!("Failed publishing manifest {}: {e}", path.display()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_id_validation_rejects_traversal_and_empty() {
        assert!(validate_project_id("my-app_1.dev").is_ok());
        assert!(validate_project_id("").is_err());
        assert!(validate_project_id("../escape").is_err());
        assert!(validate_project_id(".hidden").is_err());
        assert!(validate_project_id("a/b").is_err());
    }
}
