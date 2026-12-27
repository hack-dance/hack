//! Direct zero-`dockerd` per-project EROFS + `CAP_CONTAINER` microVM engine.
//!
//! Runs eligible OCI Compose stacks directly inside a dedicated per-project `hack-vmm`
//! microVM (`~85 ms` cold boot, `~100 MiB` `phys_footprint`, `0 MiB` immediately on `down`,
//! `~11 ms` `exec`, `~1.7 ms` freeze / `~0.1 ms` thaw) using content-addressed EROFS layers
//! from `hack-image-store` and `AF_VSOCK` port forwarding into Hack's `.hack` HTTPS router.
//!
//! The shared pool requires Apple Silicon. A direct VM can also use KVM on Linux, where
//! `host` selects the guest platform and refuses features that no guest has proved there.
//!
//! The project planner resolves supported Dockerfiles in a separate offline VM before
//! compiling a service stack. Only a new project may select the pool on ineligibility.

pub mod host;
pub mod image_ingest;
mod settle;
pub use settle::wait_for_launch;
pub mod stack_plan;

use crate::provider::process;
use crate::provider::vm_backend::HackVmmBackend;
use crate::{Candidate, CandidateError};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use image_ingest::{
    ImageStoreCli, OciImageDefaults, PlannedErofsDisk, PlannedStackImage, StackImagePlan,
};
pub use stack_plan::{
    DirectVmmEligibility, DirectVmmServiceSpec, DirectVmmStackManifest, PortForwardMapping,
    ServiceHealthTiming, ServiceMountSpec, ShareMountSpec, classify_project_eligibility,
    classify_project_eligibility_with_plan, compile_stack_manifest,
    compile_stack_manifest_with_agent,
};

const STACK_CMD_TIMEOUT: Duration = Duration::from_secs(60);
/// Caller override for returning freed guest memory to the host. Pools use their own policy.
pub const BALLOON_RECLAIM_ENV: &str = "SMOLVM_BALLOON_RECLAIM";
const STACK_CMD_TIMEOUT_HEADROOM: Duration = Duration::from_secs(15);

fn command_supervisor_timeout(timeout_ms: u64) -> Duration {
    Duration::from_millis(timeout_ms)
        .saturating_add(STACK_CMD_TIMEOUT_HEADROOM)
        .max(STACK_CMD_TIMEOUT)
}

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
        let stacks_dir = stacks_root(candidate);
        ensure_private_dir(&stacks_dir)?;
        let state_dir = project_stack_dir(candidate, project_id)?;
        ensure_private_dir(&state_dir)?;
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
        self.invoke_json(&args, command_supervisor_timeout(timeout_ms))
    }

    /// Query live services, memory telemetry, and host `phys_footprint` for a running direct stack.
    pub fn ps(
        &self,
        candidate: &Candidate,
        project_id: &str,
    ) -> Result<serde_json::Value, CandidateError> {
        let state_dir = project_stack_dir(candidate, project_id)?;
        self.invoke_json(
            &[
                "stack".to_owned(),
                "ps".to_owned(),
                "--state-dir".to_owned(),
                state_dir.display().to_string(),
                "--json".to_owned(),
            ],
            STACK_CMD_TIMEOUT,
        )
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
        self.invoke_json(&args, command_supervisor_timeout(timeout_ms))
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
        self.invoke_json(&args, STACK_CMD_TIMEOUT)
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
        self.invoke_json(&args, STACK_CMD_TIMEOUT)
    }

    /// Fetch bounded recent stdout/stderr logs for one service or all services in a running
    /// direct-vmm stack (including exited `wait_for_exit` init containers).
    #[allow(clippy::too_many_arguments)]
    pub fn logs(
        &self,
        candidate: &Candidate,
        project_id: &str,
        service: Option<&str>,
        tail_lines: Option<u32>,
        max_bytes: Option<u32>,
        timeout_ms: u64,
    ) -> Result<serde_json::Value, CandidateError> {
        let state_dir = project_stack_dir(candidate, project_id)?;
        let mut args = vec![
            "stack".to_owned(),
            "logs".to_owned(),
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
        if let Some(tail) = tail_lines {
            args.push("--tail".to_owned());
            args.push(tail.to_string());
        }
        if let Some(max) = max_bytes {
            args.push("--max-bytes".to_owned());
            args.push(max.to_string());
        }
        self.invoke_json(&args, command_supervisor_timeout(timeout_ms))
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
        self.invoke_json(&args, command_supervisor_timeout(timeout_ms))
    }

    /// Stop all services and shut down the per-project microVM cleanly (returning host RAM to 0 MiB).
    pub fn down(
        &self,
        candidate: &Candidate,
        project_id: &str,
        timeout_ms: u64,
    ) -> Result<serde_json::Value, CandidateError> {
        let state_dir = project_stack_dir(candidate, project_id)?;
        self.invoke_json(
            &[
                "stack".to_owned(),
                "down".to_owned(),
                "--state-dir".to_owned(),
                state_dir.display().to_string(),
                "--timeout-ms".to_owned(),
                timeout_ms.to_string(),
                "--json".to_owned(),
            ],
            command_supervisor_timeout(timeout_ms),
        )
    }

    /// Start every `hack-vmm stack` command here. This process can be killed while one
    /// runs. The command could then still start, change or stop the VM, so it keeps the
    /// caller's project lock for its own lifetime.
    pub(crate) fn stack_command(&self) -> std::process::Command {
        let mut command = process::clean_command(self.vmm.binary());
        // Keep an explicit opt-out. The VMM owns the default and accepted values.
        if let Some(value) = std::env::var_os(BALLOON_RECLAIM_ENV) {
            command.env(BALLOON_RECLAIM_ENV, value);
        }
        if let Some(parent) = self.vmm.libkrun_path().and_then(Path::parent) {
            #[cfg(target_os = "macos")]
            command.env("DYLD_LIBRARY_PATH", parent);
            #[cfg(not(target_os = "macos"))]
            command.env("LD_LIBRARY_PATH", parent);
        }
        crate::provider::claim::pass_on(&mut command);
        command
    }

    fn invoke_json(
        &self,
        args: &[String],
        timeout: Duration,
    ) -> Result<serde_json::Value, CandidateError> {
        let mut cmd = self.stack_command();
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = process::capture(cmd.args(&arg_refs), timeout)?;
        if !output.status.success() {
            if let Some(error) = uncertain_owner(&output.stderr) {
                return Err(error);
            }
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

/// The VMM found a record from an older Linux development build whose process
/// it cannot tie to this stack. It changed nothing.
pub(super) const OWNER_UNCERTAIN: &str = "direct_owner_uncertain";

/// Accept only the closed refusal and what it names: process numbers, or a socket
/// lock whose holder the record does not identify.
pub(super) fn uncertain_owner(stderr: &[u8]) -> Option<CandidateError> {
    let named = std::str::from_utf8(stderr)
        .ok()?
        .strip_prefix("error: VMM supervisor error while stack_owner_uncertain: ")?
        .split_once(';')?
        .0;
    let mut processes = Vec::new();
    for item in named.split(',') {
        if processes.len() == 3 {
            return None;
        }
        if item == "lock=held" {
            processes.push(item.to_owned());
            continue;
        }
        let (role, pid) = item.split_once('=')?;
        let pid: u32 = pid.parse().ok()?;
        if !matches!(role, "worker" | "proxy") {
            return None;
        }
        processes.push(format!("{role}={pid}"));
    }
    Some(CandidateError::new(OWNER_UNCERTAIN, processes.join(",")))
}

fn ensure_private_dir(path: &Path) -> Result<(), CandidateError> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(path).map_err(|e| {
        CandidateError::new(
            "direct_vmm_state_io",
            format!("Failed creating private stack state directory: {e}"),
        )
    })?;
    let meta = std::fs::symlink_metadata(path).map_err(|e| {
        CandidateError::new(
            "direct_vmm_state_io",
            format!("Failed inspecting stack state directory: {e}"),
        )
    })?;
    if !meta.file_type().is_dir() {
        return Err(CandidateError::new(
            "direct_vmm_state_io",
            "Refusing non-directory or symlinked stack state directory.",
        ));
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|e| {
        CandidateError::new(
            "direct_vmm_state_io",
            format!("Failed tightening stack state directory permissions: {e}"),
        )
    })?;
    Ok(())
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
    fn an_uncertain_owner_passes_on_only_roles_and_process_numbers() {
        let refusal = |named: &str| {
            uncertain_owner(
                format!(
                    "error: VMM supervisor error while stack_owner_uncertain: {named}; private\n"
                )
                .as_bytes(),
            )
            .map(|error| (error.code, error.message))
        };
        for named in [
            "worker=12",
            "proxy=3",
            "worker=12,proxy=3",
            "lock=held",
            "lock=held,proxy=3",
            "worker=12,lock=held,proxy=3",
        ] {
            assert_eq!(refusal(named), Some((OWNER_UNCERTAIN, named.into())));
        }
        for named in [
            "",
            "worker",
            "worker=x",
            "lock=4",
            "worker=held",
            "other=1",
            "worker=-1",
            "worker=1,lock=held,proxy=2,proxy=3",
        ] {
            assert_eq!(refusal(named), None, "{named}");
        }
        assert!(uncertain_owner(b"error: other: worker=1; text").is_none());
    }

    #[test]
    fn project_id_validation_rejects_traversal_and_empty() {
        assert!(validate_project_id("my-app_1.dev").is_ok());
        assert!(validate_project_id("").is_err());
        assert!(validate_project_id("../escape").is_err());
        assert!(validate_project_id(".hidden").is_err());
        assert!(validate_project_id("a/b").is_err());
    }

    #[test]
    fn ensure_private_dir_sets_0700_and_refuses_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let base =
            std::env::temp_dir().join(format!("hack-direct-vmm-priv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("state");
        ensure_private_dir(&dir).expect("create private dir");
        let mode = std::fs::symlink_metadata(&dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);

        let link = base.join("symlink-state");
        symlink(&dir, &link).unwrap();
        assert!(ensure_private_dir(&link).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn command_supervisor_timeout_preserves_floor_and_adds_headroom() {
        assert_eq!(command_supervisor_timeout(5_000), Duration::from_secs(60));
        assert_eq!(command_supervisor_timeout(60_000), Duration::from_secs(75));
        assert_eq!(
            command_supervisor_timeout(120_000),
            Duration::from_secs(135)
        );
    }
}
