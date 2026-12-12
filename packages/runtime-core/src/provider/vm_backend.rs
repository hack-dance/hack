//! VM backend boundary (`hack-vmm`).
//!
//! This module owns resolution, preflight, health observation, and command
//! construction for the Hack-owned `libkrun` VMM binary (`assets/native/hack-vmm`).
//!
//! # Invariants
//!
//! - [`VmBackendKind::HackVmm`] is the sole supported backend whenever
//!   `HACK_NATIVE_VMM` is unset, empty, or `"hack-vmm"`.
//! - Invalid `HACK_NATIVE_VMM` values are refused with an actionable contextual
//!   error (`invalid_vmm_backend`) rather than silently falling back.
//! - Binary and `libkrun` resolution never searches ambient `PATH`. Explicit
//!   overrides (`HACK_VMM_BINARY`, `HACK_VMM_LIBKRUN`) must be absolute paths
//!   without parent traversal (`..`) and fail explicitly if missing or invalid.
//! - Read-only observation ([`VmBackend::preflight`], [`VmBackend::health`])
//!   never mutates provider state or signals processes.
//! - [`VmBackend::stop`] requires a verified process identity before any stop
//!   mutation; a missing or mismatched identity is always refused, and Stage 1
//!   `hack-vmm` explicitly refuses unretained numeric PID termination until
//!   Stage 2 wires a retained child/supervisor or verified Linux `pidfd`.

use super::{identity, process, state};
use crate::{Candidate, CandidateError};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Environment variable selecting the VM backend (`hack-vmm`).
pub const VMM_BACKEND_ENV: &str = "HACK_NATIVE_VMM";

/// Explicit test/override path to the `hack-vmm` executable.
pub const HACK_VMM_BINARY_ENV: &str = "HACK_VMM_BINARY";

/// Explicit test/override path to the `libkrun` dynamic library.
pub const HACK_VMM_LIBKRUN_ENV: &str = "HACK_VMM_LIBKRUN";

/// Default bounded timeout for VMM CLI subcommands (`version`, `inspect-abi`,
/// `boot --dry-run`, `machine stop`).
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// Default bounded timeout for `libkrun` control-socket probes.
pub const DEFAULT_CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum Unix socket path length on macOS (`sizeof(sockaddr_un.sun_path) - 1`).
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 103;

/// Hard response cap for `libkrun` control-socket JSON replies (`64 KiB`).
pub const MAX_CONTROL_RESPONSE_BYTES: usize = 64 * 1024;

/// Minimum `hack-vm-protocol` version required from `hack-vmm`.
pub const MIN_HACK_VMM_PROTOCOL_VERSION: u16 = 2;

/// VM backend implementation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VmBackendKind {
    /// Hack-owned `libkrun` VMM binary (`assets/native/hack-vmm`).
    #[default]
    HackVmm,
}

impl VmBackendKind {
    /// Canonical lowercase CLI/environment string for this backend.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HackVmm => "hack-vmm",
        }
    }

    /// Parse an optional `HACK_NATIVE_VMM` value strictly.
    ///
    /// `None`, `Some("")`, and `Some("hack-vmm")` select [`Self::HackVmm`].
    /// Any other value is refused with `invalid_vmm_backend` so a typo never
    /// silently falls back.
    pub fn parse(value: Option<&str>) -> Result<Self, CandidateError> {
        match value {
            None | Some("") | Some("hack-vmm") => Ok(Self::HackVmm),
            Some(_) => Err(CandidateError::new(
                "invalid_vmm_backend",
                "HACK_NATIVE_VMM must be 'hack-vmm' (or unset); refusing silent fallback.",
            )),
        }
    }

    /// Read and validate [`VMM_BACKEND_ENV`] from the current process environment.
    pub fn from_environment() -> Result<Self, CandidateError> {
        match std::env::var(VMM_BACKEND_ENV) {
            Ok(value) => Self::parse(Some(&value)),
            Err(std::env::VarError::NotPresent) => Self::parse(None),
            Err(std::env::VarError::NotUnicode(_)) => Err(CandidateError::new(
                "invalid_vmm_backend",
                "HACK_NATIVE_VMM must be valid UTF-8 ('hack-vmm' or unset); refusing silent fallback.",
            )),
        }
    }
}

/// Resolved backend executable and protocol identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmBackendIdentity {
    /// Selected backend implementation.
    pub kind: VmBackendKind,
    /// Resolved executable path.
    pub binary: PathBuf,
    /// Reported backend version string when available.
    pub version: Option<String>,
    /// Reported guest agent protocol version when available.
    pub protocol_version: Option<u16>,
    /// Resolved `libkrun` dynamic library path when available.
    pub libkrun_path: Option<PathBuf>,
}

/// Read-only preflight result for a VM backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmPreflightReport {
    /// Selected backend implementation.
    pub kind: VmBackendKind,
    /// `true` only when the backend binary, protocol, and required `libkrun`
    /// symbols all passed verification.
    pub ready: bool,
    /// Resolved backend executable path.
    pub binary: PathBuf,
    /// Reported backend version string.
    pub version: Option<String>,
    /// Reported guest agent protocol version.
    pub protocol_version: Option<u16>,
    /// Resolved `libkrun` shared library path.
    pub libkrun_path: Option<PathBuf>,
    /// Whether all required `libkrun` ABI symbols are exported.
    pub required_abi_present: bool,
    /// Optional `libkrun` extension symbols discovered (`krun_set_control_socket`, etc.).
    pub optional_abi_symbols: Vec<String>,
    /// Required `libkrun` ABI symbols missing from the library (empty when ready).
    pub missing_abi_symbols: Vec<String>,
    /// Human-readable summary or refusal detail.
    pub detail: Option<String>,
}

/// Observed VM lifecycle state returned by [`VmBackend::health`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VmLifecycleState {
    /// No verified VM process or live control socket is active.
    Stopped,
    /// Verified VM process is running (and control socket answered healthy if configured).
    Running,
    /// VM process is alive, or control socket is present, but control health failed.
    Degraded,
    /// Liveness could not be positively established on this host.
    Unknown,
}

/// Structured read-only health observation for a VM instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmHealthStatus {
    /// Selected backend implementation.
    pub kind: VmBackendKind,
    /// Observed lifecycle state.
    pub state: VmLifecycleState,
    /// Verified PID when a recorded process was observed alive.
    pub pid: Option<i32>,
    /// Control socket path queried, if any.
    pub control_socket: Option<PathBuf>,
    /// Active guest memory in MiB reported by the control socket, if available.
    pub guest_memory_mib: Option<u64>,
    /// Optional diagnostic detail.
    pub detail: Option<String>,
}

/// Inspectable command specification built by [`VmBackend::launch_command`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmCommandSpec {
    /// Absolute executable path.
    pub program: PathBuf,
    /// Command-line arguments in exact invocation order.
    pub args: Vec<String>,
    /// Explicit environment entries passed on top of a clean environment.
    pub env: Vec<(String, String)>,
}

impl VmCommandSpec {
    /// Convert this specification into a credential-blind [`std::process::Command`].
    pub fn into_clean_command(&self) -> std::process::Command {
        let mut command = process::clean_command(&self.program);
        command.args(&self.args);
        for (key, value) in &self.env {
            command.env(key, value);
        }
        command
    }
}

/// Inputs for launching or dry-running a VM through [`VmBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmLaunchRequest {
    /// Diagnostic machine label for `hack-vmm`.
    pub machine: String,
    /// Absolute path to a validated `hack-vmm` JSON `VmConfig` (required for `hack-vmm`).
    pub config_path: Option<PathBuf>,
    /// Optional host path capturing guest console logs.
    pub console_log: Option<PathBuf>,
    /// When `true`, validate config and `libkrun` readiness without entering the hypervisor.
    pub dry_run: bool,
    /// Bounded wall-clock deadline for the launch/dry-run command.
    pub timeout: Duration,
}

impl VmLaunchRequest {
    /// Construct a `hack-vmm` dry-run readiness request for `config_path`.
    pub fn dry_run_config(machine: impl Into<String>, config_path: impl Into<PathBuf>) -> Self {
        Self {
            machine: machine.into(),
            config_path: Some(config_path.into()),
            console_log: None,
            dry_run: true,
            timeout: DEFAULT_COMMAND_TIMEOUT,
        }
    }
}

/// Inputs for stopping a VM instance cleanly through [`VmBackend::stop`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmStopRequest {
    /// Machine identifier.
    pub machine: String,
    /// Recorded process identity verified before any signal is sent.
    pub process: Option<identity::ProcessIdentity>,
    /// Optional `libkrun` control Unix socket path for graceful pause/quiesce.
    pub control_socket: Option<PathBuf>,
    /// Bounded wait for process exit after requesting shutdown.
    pub timeout: Duration,
}

/// Unified VM backend boundary for Hack-owned `hack-vmm`.
///
/// Lifecycle callers retain admission, leases, durable owner receipts, and
/// recovery decisions. Backend implementations perform bounded preflight,
/// observation, launch, and identity-verified stop operations.
pub trait VmBackend {
    /// Return which backend implementation this adapter targets.
    fn kind(&self) -> VmBackendKind;

    /// Return the resolved executable and protocol identity of this backend.
    fn identity(&self) -> Result<VmBackendIdentity, CandidateError>;

    /// Run read-only preflight checks without mutating state or booting a VM.
    fn preflight(&self) -> Result<VmPreflightReport, CandidateError>;

    /// Inspect VM health/liveness without mutating state.
    fn health(
        &self,
        process: Option<&identity::ProcessIdentity>,
        control_socket: Option<&Path>,
    ) -> Result<VmHealthStatus, CandidateError>;

    /// Build the exact clean command used to launch or dry-run the VM.
    fn launch_command(&self, request: &VmLaunchRequest) -> Result<VmCommandSpec, CandidateError>;

    /// Execute the launch or dry-run command within `request.timeout`.
    fn launch(&self, request: &VmLaunchRequest) -> Result<String, CandidateError>;

    /// Request VM stop cleanly, verifying process identity before signaling.
    fn stop(&self, request: &VmStopRequest) -> Result<(), CandidateError>;
}

/// Adapter implementing [`VmBackend`] against Hack's `hack-vmm` CLI and
/// `libkrun` control-socket contract.
#[derive(Debug, Clone)]
pub struct HackVmmBackend {
    binary: PathBuf,
    libkrun_path: Option<PathBuf>,
    command_timeout: Duration,
    control_timeout: Duration,
}

#[derive(Debug, Deserialize)]
struct HackVmmVersionPayload {
    name: String,
    version: String,
    protocol_version: u16,
}

#[derive(Debug, Deserialize)]
struct HackVmmAbiSymbol {
    name: String,
    required: bool,
    present: bool,
}

#[derive(Debug, Deserialize)]
struct HackVmmAbiInspection {
    library_path: String,
    all_required_present: bool,
    symbols: Vec<HackVmmAbiSymbol>,
}

#[derive(Debug, Deserialize)]
struct HackVmmBootReadiness {
    ready: bool,
    dry_run: bool,
    #[serde(default)]
    missing_required_symbols: Vec<String>,
}

/// Maximum cached ready preflight reports retained in-process before clearing.
const MAX_PREFLIGHT_CACHE_ENTRIES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FileStamp {
    path: PathBuf,
    dev: u64,
    ino: u64,
    len: u64,
    mtime_sec: i64,
    mtime_nsec: i64,
    ctime_sec: i64,
    ctime_nsec: i64,
}

impl FileStamp {
    fn for_path(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(Self {
            path: path.to_path_buf(),
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            mtime_sec: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime_sec: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PreflightCacheKey {
    binary: FileStamp,
    libkrun: FileStamp,
}

static PREFLIGHT_CACHE: OnceLock<Mutex<HashMap<PreflightCacheKey, VmPreflightReport>>> =
    OnceLock::new();

fn preflight_cache_get(key: &PreflightCacheKey) -> Option<VmPreflightReport> {
    let map = PREFLIGHT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    map.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(key)
        .cloned()
}

fn preflight_cache_insert(key: PreflightCacheKey, report: VmPreflightReport) {
    let map = PREFLIGHT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.len() >= MAX_PREFLIGHT_CACHE_ENTRIES && !guard.contains_key(&key) {
        guard.clear();
    }
    guard.insert(key, report);
}

#[derive(Debug, Deserialize)]
struct ControlReply {
    ok: bool,
    #[serde(default)]
    status: String,
    #[serde(default)]
    memory_mib: Option<u64>,
    #[serde(default)]
    detail: Option<String>,
}

impl HackVmmBackend {
    /// Resolve `hack-vmm` and optional `libkrun` from the candidate layout and
    /// explicit environment overrides (`HACK_VMM_BINARY`, `HACK_VMM_LIBKRUN`).
    pub fn resolve(candidate: &Candidate) -> Result<Self, CandidateError> {
        let binary_override = read_optional_env(HACK_VMM_BINARY_ENV)?;
        let libkrun_override = read_optional_env(HACK_VMM_LIBKRUN_ENV)?;
        Self::resolve_with_overrides(
            candidate,
            binary_override.as_deref(),
            libkrun_override.as_deref(),
        )
    }

    /// Resolve `hack-vmm` and `libkrun` with explicit injectable overrides for testing.
    pub fn resolve_with_overrides(
        candidate: &Candidate,
        binary_override: Option<&str>,
        libkrun_override: Option<&str>,
    ) -> Result<Self, CandidateError> {
        let binary = resolve_hack_vmm_binary(candidate, binary_override)?;
        let libkrun_path = resolve_libkrun_library(candidate, &binary, libkrun_override)?;
        Ok(Self {
            binary,
            libkrun_path,
            command_timeout: DEFAULT_COMMAND_TIMEOUT,
            control_timeout: DEFAULT_CONTROL_TIMEOUT,
        })
    }

    /// Construct a [`HackVmmBackend`] directly from explicit validated paths (primarily for tests).
    pub fn from_paths(
        binary: impl Into<PathBuf>,
        libkrun_path: Option<PathBuf>,
    ) -> Result<Self, CandidateError> {
        let binary = binary.into();
        validate_executable_file(&binary, "hack_vmm_binary_invalid", "hack-vmm binary")?;
        if let Some(libkrun) = &libkrun_path {
            validate_regular_or_symlink_file(
                libkrun,
                "hack_vmm_libkrun_missing",
                "libkrun library",
            )?;
        }
        Ok(Self {
            binary,
            libkrun_path,
            command_timeout: DEFAULT_COMMAND_TIMEOUT,
            control_timeout: DEFAULT_CONTROL_TIMEOUT,
        })
    }

    /// Override the bounded command timeout for this backend instance.
    pub fn with_command_timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout;
        self
    }

    /// Override the bounded control-socket timeout for this backend instance.
    pub fn with_control_timeout(mut self, timeout: Duration) -> Self {
        self.control_timeout = timeout;
        self
    }

    /// Resolved `hack-vmm` binary path.
    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// Resolved `libkrun` dynamic library path, if found.
    pub fn libkrun_path(&self) -> Option<&Path> {
        self.libkrun_path.as_deref()
    }

    fn require_libkrun(&self) -> Result<&Path, CandidateError> {
        self.libkrun_path.as_deref().ok_or_else(|| {
            let library = libkrun_library_names()[0];
            CandidateError::new(
                "hack_vmm_libkrun_missing",
                format!(
                    "{library} was not found beside hack-vmm or in the prepared provider tree. Run `hack native setup` or set HACK_VMM_LIBKRUN to an absolute {library} path."
                ),
            )
        })
    }

    fn query_version(&self) -> Result<HackVmmVersionPayload, CandidateError> {
        let mut command = process::clean_command(&self.binary);
        command.args(["version", "--json"]);
        let output = process::capture(&mut command, self.command_timeout)?;
        if !output.status.success() {
            return Err(CandidateError::new(
                "hack_vmm_command_failed",
                format!(
                    "hack-vmm version exited {}; {}",
                    output.status,
                    bounded_stderr(&output.stderr)
                ),
            ));
        }
        let payload: HackVmmVersionPayload =
            serde_json::from_slice(&output.stdout).map_err(|error| {
                CandidateError::new(
                    "hack_vmm_protocol",
                    format!("Invalid JSON from `hack-vmm version --json`: {error}"),
                )
            })?;
        if payload.name != "hack-vmm" {
            return Err(CandidateError::new(
                "hack_vmm_protocol",
                "Unexpected executable identity returned by `hack-vmm version --json`.",
            ));
        }
        if payload.protocol_version < MIN_HACK_VMM_PROTOCOL_VERSION {
            return Err(CandidateError::new(
                "hack_vmm_protocol",
                format!(
                    "hack-vmm reported protocol v{}, but v{} or newer is required.",
                    payload.protocol_version, MIN_HACK_VMM_PROTOCOL_VERSION
                ),
            ));
        }
        Ok(payload)
    }

    fn inspect_abi(&self, libkrun: &Path) -> Result<HackVmmAbiInspection, CandidateError> {
        let mut command = process::clean_command(&self.binary);
        command.args(["inspect-abi", "--libkrun"]).arg(libkrun);
        if let Some(dir) = libkrun.parent() {
            command.env(library_path_env_var(), dir);
        }
        let output = process::capture(&mut command, self.command_timeout)?;
        // `hack-vmm inspect-abi` exits 0 when all required symbols are present and
        // exits 2 with a structured JSON report when required symbols are missing.
        let exit_code = output.status.code();
        if !output.status.success() && exit_code != Some(2) {
            return Err(CandidateError::new(
                "hack_vmm_abi_failed",
                format!(
                    "hack-vmm inspect-abi exited {}; {}",
                    output.status,
                    bounded_stderr(&output.stderr)
                ),
            ));
        }
        serde_json::from_slice(&output.stdout).map_err(|error| {
            CandidateError::new(
                "hack_vmm_protocol",
                format!("Invalid JSON from `hack-vmm inspect-abi`: {error}"),
            )
        })
    }
}

impl VmBackend for HackVmmBackend {
    fn kind(&self) -> VmBackendKind {
        VmBackendKind::HackVmm
    }

    fn identity(&self) -> Result<VmBackendIdentity, CandidateError> {
        let version = self.query_version()?;
        Ok(VmBackendIdentity {
            kind: VmBackendKind::HackVmm,
            binary: self.binary.clone(),
            version: Some(version.version),
            protocol_version: Some(version.protocol_version),
            libkrun_path: self.libkrun_path.clone(),
        })
    }

    fn preflight(&self) -> Result<VmPreflightReport, CandidateError> {
        let Some(libkrun) = self.libkrun_path.as_deref() else {
            let _ = self.query_version()?;
            return Err(self.require_libkrun().unwrap_err());
        };
        let cache_key = FileStamp::for_path(&self.binary)
            .zip(FileStamp::for_path(libkrun))
            .map(|(binary, libkrun)| PreflightCacheKey { binary, libkrun });
        if let Some(key) = &cache_key
            && let Some(cached) = preflight_cache_get(key)
        {
            return Ok(cached);
        }

        // Run the two independent read-only probes concurrently so cold preflight pays
        // one subprocess latency instead of two sequential spawns, while preserving exact
        // `query_version` -> `inspect_abi` error precedence.
        let (version_res, abi_res) = std::thread::scope(|scope| {
            let version_handle = scope.spawn(|| self.query_version());
            let abi_res = self.inspect_abi(libkrun);
            let version_res = version_handle.join().unwrap_or_else(|_| {
                Err(CandidateError::new(
                    "hack_vmm_command_failed",
                    "hack-vmm version probe thread panicked.",
                ))
            });
            (version_res, abi_res)
        });
        let version = version_res?;
        let abi = abi_res?;

        let missing_abi_symbols: Vec<String> = abi
            .symbols
            .iter()
            .filter(|symbol| symbol.required && !symbol.present)
            .map(|symbol| symbol.name.clone())
            .collect();
        let optional_abi_symbols: Vec<String> = abi
            .symbols
            .iter()
            .filter(|symbol| !symbol.required && symbol.present)
            .map(|symbol| symbol.name.clone())
            .collect();
        let ready = abi.all_required_present && missing_abi_symbols.is_empty();
        let detail = if ready {
            None
        } else {
            Some(format!(
                "libkrun at {} is missing required ABI symbols: {}",
                abi.library_path,
                missing_abi_symbols.join(", ")
            ))
        };

        let report = VmPreflightReport {
            kind: VmBackendKind::HackVmm,
            ready,
            binary: self.binary.clone(),
            version: Some(version.version),
            protocol_version: Some(version.protocol_version),
            libkrun_path: Some(libkrun.to_path_buf()),
            required_abi_present: ready,
            optional_abi_symbols,
            missing_abi_symbols,
            detail,
        };
        if report.ready
            && let Some(key) = cache_key
        {
            preflight_cache_insert(key, report.clone());
        }
        Ok(report)
    }

    fn health(
        &self,
        process: Option<&identity::ProcessIdentity>,
        control_socket: Option<&Path>,
    ) -> Result<VmHealthStatus, CandidateError> {
        let control_probe = match control_socket {
            Some(socket_path) if socket_path.try_exists().map_err(state::io)? => {
                Some(send_control_command(
                    socket_path,
                    r#"{"op":"query_memory"}"#,
                    self.control_timeout,
                ))
            }
            _ => None,
        };
        let mut status = observe_process_health(
            VmBackendKind::HackVmm,
            &self.binary,
            process,
            control_socket,
        )?;

        if let Some(probe) = control_probe {
            match probe {
                Ok(reply) if reply.ok => {
                    status.guest_memory_mib = reply.memory_mib;
                    if process.is_none() {
                        status.state = VmLifecycleState::Running;
                    }
                    if let Some(detail) = reply.detail {
                        status.detail = Some(detail);
                    }
                }
                Ok(reply) => {
                    status.state = VmLifecycleState::Degraded;
                    status.detail = Some(reply.detail.unwrap_or_else(|| {
                        format!(
                            "hack-vmm control socket reported unhealthy status '{}'.",
                            reply.status
                        )
                    }));
                }
                Err(error) => {
                    status.state = VmLifecycleState::Degraded;
                    status.detail = Some(error.message);
                }
            }
        }
        Ok(status)
    }

    fn launch_command(&self, request: &VmLaunchRequest) -> Result<VmCommandSpec, CandidateError> {
        let config_path = request.config_path.as_deref().ok_or_else(|| {
            CandidateError::new(
                "hack_vmm_config_missing",
                "hack-vmm launch requires an absolute VmConfig JSON file path.",
            )
        })?;
        validate_absolute_no_parent_traversal(
            config_path,
            "hack_vmm_config_invalid",
            "hack-vmm config path",
        )?;
        let libkrun = self.require_libkrun()?;

        let mut args = vec![
            "boot".to_owned(),
            "--config".to_owned(),
            config_path.display().to_string(),
            "--libkrun".to_owned(),
            libkrun.display().to_string(),
        ];
        if request.dry_run {
            args.push("--dry-run".to_owned());
            args.push("--json".to_owned());
        } else if let Some(console_log) = &request.console_log {
            validate_absolute_no_parent_traversal(
                console_log,
                "hack_vmm_console_log_invalid",
                "hack-vmm console log path",
            )?;
            args.push("--console-log".to_owned());
            args.push(console_log.display().to_string());
        }

        let mut env = Vec::new();
        if let Some(dir) = libkrun.parent() {
            env.push((library_path_env_var().to_owned(), dir.display().to_string()));
        }
        Ok(VmCommandSpec {
            program: self.binary.clone(),
            args,
            env,
        })
    }

    fn launch(&self, request: &VmLaunchRequest) -> Result<String, CandidateError> {
        if !request.dry_run {
            // Plain `hack-vmm boot` enters the foreground worker directly and
            // does not exit while the VM is healthy; capturing it until exit
            // would kill a running VM at the timeout. Stage 2 will supervise a
            // retained child handle with a bounded readiness handshake.
            return Err(CandidateError::new(
                "hack_vmm_stage1_preflight_only",
                "Stage 1 HackVmmBackend::launch supports only dry_run=true; live VM boot requires Stage 2 retained child supervision and readiness handshake.",
            ));
        }

        let spec = self.launch_command(request)?;
        let output = process::capture(&mut spec.into_clean_command(), request.timeout)?;
        let exit_code = output.status.code();
        if !output.status.success() && exit_code != Some(2) {
            return Err(CandidateError::new(
                "hack_vmm_command_failed",
                format!(
                    "hack-vmm boot --dry-run exited {}; {}",
                    output.status,
                    bounded_stderr(&output.stderr)
                ),
            ));
        }
        let report: HackVmmBootReadiness =
            serde_json::from_slice(&output.stdout).map_err(|error| {
                CandidateError::new(
                    "hack_vmm_protocol",
                    format!("Invalid JSON from `hack-vmm boot --dry-run --json`: {error}"),
                )
            })?;
        if !report.dry_run {
            return Err(CandidateError::new(
                "hack_vmm_protocol",
                "hack-vmm dry-run response did not confirm dry_run=true.",
            ));
        }
        if !report.ready {
            let missing = if report.missing_required_symbols.is_empty() {
                String::new()
            } else {
                format!(
                    " Missing symbols: {}.",
                    report.missing_required_symbols.join(", ")
                )
            };
            return Err(CandidateError::new(
                "hack_vmm_not_ready",
                format!("hack-vmm dry-run reported VM configuration is not ready.{missing}"),
            ));
        }
        String::from_utf8(output.stdout)
            .map_err(|_| CandidateError::new("hack_vmm_protocol", "Non-UTF8 hack-vmm response."))
    }

    fn stop(&self, request: &VmStopRequest) -> Result<(), CandidateError> {
        let Some(recorded) = &request.process else {
            return Err(CandidateError::new(
                "hack_vmm_identity_missing",
                "Refusing to stop or pause hack-vmm without a verified process identity.",
            ));
        };
        if !identity::alive(recorded.pid)? {
            return Ok(());
        }

        // Verify process identity before considering any mutation. On hosts
        // without native identity inspection (e.g. Linux Stage 1 before pidfd
        // ownership), refuse explicitly rather than falling back to numeric
        // PID signaling or an unauthenticated control-socket pause.
        let observed = match identity::observe(recorded.pid) {
            Ok(observed) => observed,
            Err(error) if error.code == "unsupported_host" => {
                return Err(CandidateError::new(
                    "hack_vmm_stage1_stop_unsupported",
                    "Stage 1 hack-vmm stop requires a retained child handle or verified pidfd ownership; unauthenticated pause and numeric PID signaling are refused.",
                ));
            }
            Err(error) => return Err(error),
        };
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        identity::verify(recorded, &observed, &self.binary, uid)?;

        // Stage 1 does not retain a child handle, supervisor channel, or
        // Linux pidfd for `hack-vmm`. Issuing `observe` followed by numeric
        // `kill(pid, SIGTERM)` and `kill(pid, 0)` polling still races with PID
        // reuse and cannot distinguish an unreaped zombie from a live process.
        // Refuse live unretained stop explicitly until Stage 2 owns the child.
        Err(CandidateError::new(
            "hack_vmm_stage1_stop_unsupported",
            "Stage 1 hack-vmm stop refuses unretained numeric PID termination and unauthenticated control-socket pause; live stop requires Stage 2 retained child/supervisor or pidfd ownership.",
        ))
    }
}

/// Concrete backend returned by [`select`] or [`select_from_environment`].
#[derive(Debug, Clone)]
pub enum SelectedVmBackend {
    /// Hack-owned `hack-vmm` backend.
    HackVmm(HackVmmBackend),
}

impl VmBackend for SelectedVmBackend {
    fn kind(&self) -> VmBackendKind {
        match self {
            Self::HackVmm(backend) => backend.kind(),
        }
    }

    fn identity(&self) -> Result<VmBackendIdentity, CandidateError> {
        match self {
            Self::HackVmm(backend) => backend.identity(),
        }
    }

    fn preflight(&self) -> Result<VmPreflightReport, CandidateError> {
        match self {
            Self::HackVmm(backend) => backend.preflight(),
        }
    }

    fn health(
        &self,
        process: Option<&identity::ProcessIdentity>,
        control_socket: Option<&Path>,
    ) -> Result<VmHealthStatus, CandidateError> {
        match self {
            Self::HackVmm(backend) => backend.health(process, control_socket),
        }
    }

    fn launch_command(&self, request: &VmLaunchRequest) -> Result<VmCommandSpec, CandidateError> {
        match self {
            Self::HackVmm(backend) => backend.launch_command(request),
        }
    }

    fn launch(&self, request: &VmLaunchRequest) -> Result<String, CandidateError> {
        match self {
            Self::HackVmm(backend) => backend.launch(request),
        }
    }

    fn stop(&self, request: &VmStopRequest) -> Result<(), CandidateError> {
        match self {
            Self::HackVmm(backend) => backend.stop(request),
        }
    }
}

/// Construct the explicitly chosen [`SelectedVmBackend`] for `candidate`.
pub fn select(
    candidate: &Candidate,
    kind: VmBackendKind,
) -> Result<SelectedVmBackend, CandidateError> {
    match kind {
        VmBackendKind::HackVmm => Ok(SelectedVmBackend::HackVmm(HackVmmBackend::resolve(
            candidate,
        )?)),
    }
}

/// Read `HACK_NATIVE_VMM` strictly and construct the corresponding [`SelectedVmBackend`].
pub fn select_from_environment(candidate: &Candidate) -> Result<SelectedVmBackend, CandidateError> {
    select(candidate, VmBackendKind::from_environment()?)
}

fn read_optional_env(name: &str) -> Result<Option<String>, CandidateError> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(CandidateError::new(
            "invalid_vmm_env",
            format!("{name} must be valid UTF-8."),
        )),
    }
}

fn validate_absolute_no_parent_traversal(
    path: &Path,
    code: &'static str,
    label: &str,
) -> Result<(), CandidateError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(CandidateError::new(
            code,
            format!("{label} must be an absolute path without parent traversal ('..')."),
        ));
    }
    Ok(())
}

fn validate_executable_file(
    path: &Path,
    code: &'static str,
    label: &str,
) -> Result<(), CandidateError> {
    validate_absolute_no_parent_traversal(path, code, label)?;
    let meta = fs::symlink_metadata(path).map_err(|_| {
        CandidateError::new(
            code,
            format!("{label} does not exist at {}.", path.display()),
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(CandidateError::new(
            code,
            format!("{label} must be a regular non-symlink file."),
        ));
    }
    if meta.permissions().mode() & 0o111 == 0 {
        return Err(CandidateError::new(
            code,
            format!("{label} at {} is not executable.", path.display()),
        ));
    }
    Ok(())
}

fn validate_regular_or_symlink_file(
    path: &Path,
    code: &'static str,
    label: &str,
) -> Result<(), CandidateError> {
    validate_absolute_no_parent_traversal(path, code, label)?;
    let meta = fs::metadata(path).map_err(|_| {
        CandidateError::new(
            code,
            format!("{label} does not exist at {}.", path.display()),
        )
    })?;
    if !meta.is_file() {
        return Err(CandidateError::new(
            code,
            format!(
                "{label} at {} must resolve to a regular file.",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn resolve_hack_vmm_binary(
    candidate: &Candidate,
    override_raw: Option<&str>,
) -> Result<PathBuf, CandidateError> {
    if let Some(raw) = override_raw {
        if raw.trim().is_empty() {
            return Err(CandidateError::new(
                "hack_vmm_binary_invalid",
                "HACK_VMM_BINARY is set but empty; provide an absolute executable path or unset it.",
            ));
        }
        let path = PathBuf::from(raw);
        validate_executable_file(&path, "hack_vmm_binary_invalid", "HACK_VMM_BINARY")?;
        return Ok(path);
    }

    let mut candidates = Vec::new();
    if let Some(exe_dir) = candidate.executable.parent() {
        candidates.push(exe_dir.join("hack-vmm"));
        candidates.push(exe_dir.join("assets/native/hack-vmm"));
        if let Some(dir_name) = exe_dir.file_name() {
            let mut sibling_name = dir_name.to_os_string();
            sibling_name.push(".vmm");
            candidates.push(
                exe_dir
                    .with_file_name(sibling_name)
                    .join("assets/native/hack-vmm"),
            );
        }
    }
    candidates.push(candidate.checkout.join("assets/native/hack-vmm"));
    candidates.push(candidate.state_root.join("providers/hack-vmm/bin/hack-vmm"));

    for path in &candidates {
        if let Ok(meta) = fs::symlink_metadata(path) {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(CandidateError::new(
                    "hack_vmm_binary_invalid",
                    format!(
                        "Staged hack-vmm at {} must be a regular non-symlink executable.",
                        path.display()
                    ),
                ));
            }
            if meta.permissions().mode() & 0o111 == 0 {
                return Err(CandidateError::new(
                    "hack_vmm_binary_invalid",
                    format!("Staged hack-vmm at {} is not executable.", path.display()),
                ));
            }
            return Ok(path.clone());
        }
    }

    Err(CandidateError::new(
        "hack_vmm_unavailable",
        "hack-vmm binary was not found in <bundle>.vmm/assets/native/hack-vmm, assets/native/hack-vmm, providers/hack-vmm/bin/hack-vmm, or beside hack-native. Build with `scripts/build-native-candidate.sh` or set HACK_VMM_BINARY.",
    ))
}

fn library_path_env_var() -> &'static str {
    if cfg!(target_os = "macos") {
        "DYLD_LIBRARY_PATH"
    } else {
        "LD_LIBRARY_PATH"
    }
}

fn libkrun_library_names() -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        &["libkrun.dylib", "libkrun.2.dylib", "libkrun.1.dylib"]
    } else {
        &["libkrun.so", "libkrun.so.2", "libkrun.so.1"]
    }
}

fn resolve_libkrun_library(
    candidate: &Candidate,
    binary: &Path,
    override_raw: Option<&str>,
) -> Result<Option<PathBuf>, CandidateError> {
    if let Some(raw) = override_raw {
        if raw.trim().is_empty() {
            return Err(CandidateError::new(
                "hack_vmm_libkrun_missing",
                "HACK_VMM_LIBKRUN is set but empty; provide an absolute libkrun shared library path or unset it.",
            ));
        }
        let path = PathBuf::from(raw);
        validate_regular_or_symlink_file(&path, "hack_vmm_libkrun_missing", "HACK_VMM_LIBKRUN")?;
        return Ok(Some(path));
    }

    let mut search_dirs = Vec::new();
    if let Some(bin_dir) = binary.parent() {
        search_dirs.push(bin_dir.join("lib"));
        search_dirs.push(bin_dir.to_path_buf());
        if let Some(parent) = bin_dir.parent() {
            search_dirs.push(parent.join("lib"));
        }
    }
    search_dirs.push(candidate.state_root.join("providers/hack-vmm/lib"));
    search_dirs.push(super::artifact::legacy_smolvm_root(candidate).join("lib"));

    for dir in search_dirs {
        for name in libkrun_library_names() {
            let path = dir.join(name);
            if fs::metadata(&path).is_ok_and(|meta| meta.is_file()) {
                return Ok(Some(path));
            }
        }
    }
    Ok(None)
}

fn observe_process_health(
    kind: VmBackendKind,
    expected_binary: &Path,
    process: Option<&identity::ProcessIdentity>,
    control_socket: Option<&Path>,
) -> Result<VmHealthStatus, CandidateError> {
    let Some(recorded) = process else {
        return Ok(VmHealthStatus {
            kind,
            state: VmLifecycleState::Stopped,
            pid: None,
            control_socket: control_socket.map(Path::to_path_buf),
            guest_memory_mib: None,
            detail: None,
        });
    };

    if !identity::alive(recorded.pid)? {
        return Ok(VmHealthStatus {
            kind,
            state: VmLifecycleState::Stopped,
            pid: None,
            control_socket: control_socket.map(Path::to_path_buf),
            guest_memory_mib: None,
            detail: None,
        });
    }

    match identity::observe(recorded.pid) {
        Ok(observed) => {
            // SAFETY: geteuid has no preconditions.
            let uid = unsafe { libc::geteuid() };
            identity::verify(recorded, &observed, expected_binary, uid)?;
            Ok(VmHealthStatus {
                kind,
                state: VmLifecycleState::Running,
                pid: Some(recorded.pid),
                control_socket: control_socket.map(Path::to_path_buf),
                guest_memory_mib: None,
                detail: None,
            })
        }
        Err(error) if error.code == "unsupported_host" => Ok(VmHealthStatus {
            kind,
            state: VmLifecycleState::Unknown,
            pid: Some(recorded.pid),
            control_socket: control_socket.map(Path::to_path_buf),
            guest_memory_mib: None,
            detail: Some(error.message),
        }),
        Err(error) => Err(error),
    }
}

fn remaining_poll_ms(deadline: Instant, stage: &str) -> Result<libc::c_int, CandidateError> {
    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
        return Err(CandidateError::new(
            "hack_vmm_control_timeout",
            format!("Timed out while {stage} hack-vmm control socket."),
        ));
    };
    if remaining.is_zero() {
        return Err(CandidateError::new(
            "hack_vmm_control_timeout",
            format!("Timed out while {stage} hack-vmm control socket."),
        ));
    }
    let ms = remaining.as_millis().clamp(1, i32::MAX as u128);
    Ok(ms as libc::c_int)
}

fn poll_fd_until(
    fd: libc::c_int,
    events: libc::c_short,
    deadline: Instant,
    stage: &str,
) -> Result<(), CandidateError> {
    loop {
        let timeout_ms = remaining_poll_ms(deadline, stage)?;
        let mut pfd = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        // SAFETY: `pfd` points to a single valid `pollfd` struct.
        let ready = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if ready > 0 {
            return Ok(());
        }
        if ready == 0 {
            return Err(CandidateError::new(
                "hack_vmm_control_timeout",
                format!("Timed out while {stage} hack-vmm control socket."),
            ));
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(CandidateError::new(
            "hack_vmm_control_io",
            format!("poll failed while {stage} hack-vmm control socket: {err}"),
        ));
    }
}

fn connect_unix_with_deadline(
    socket_path: &Path,
    deadline: Instant,
) -> Result<UnixStream, CandidateError> {
    let bytes = socket_path.as_os_str().as_encoded_bytes();
    let max_sun_path =
        std::mem::size_of_val(&unsafe { std::mem::zeroed::<libc::sockaddr_un>() }.sun_path)
            .saturating_sub(1);
    if bytes.is_empty()
        || bytes.len() > MAX_UNIX_SOCKET_PATH_BYTES
        || bytes.len() > max_sun_path
        || bytes.contains(&0)
    {
        return Err(CandidateError::new(
            "hack_vmm_control_socket_invalid",
            format!(
                "hack-vmm control socket path must be non-empty, NUL-free, and <= {MAX_UNIX_SOCKET_PATH_BYTES} bytes."
            ),
        ));
    }

    // SAFETY: creating a Unix domain stream socket with valid constants.
    let raw_fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if raw_fd < 0 {
        return Err(state::io(io::Error::last_os_error()));
    }
    // SAFETY: `raw_fd` is a newly created, valid owned file descriptor.
    let owned_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let fd = owned_fd.as_raw_fd();

    // SAFETY: fcntl on our owned socket fd to set FD_CLOEXEC and O_NONBLOCK.
    unsafe {
        let fd_flags = libc::fcntl(fd, libc::F_GETFD);
        if fd_flags < 0 || libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) < 0 {
            return Err(state::io(io::Error::last_os_error()));
        }
        let status_flags = libc::fcntl(fd, libc::F_GETFL);
        if status_flags < 0 || libc::fcntl(fd, libc::F_SETFL, status_flags | libc::O_NONBLOCK) < 0 {
            return Err(state::io(io::Error::last_os_error()));
        }
    }

    // SAFETY: zero-initializing POD `sockaddr_un` and copying validated NUL-free bytes.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            addr.sun_path.as_mut_ptr().cast::<u8>(),
            bytes.len(),
        );
    }
    let addr_len =
        (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;

    loop {
        let remaining_ms = remaining_poll_ms(deadline, "connecting to")?;
        // SAFETY: `addr` is properly initialized and `addr_len` bounds the path.
        let rc = unsafe { libc::connect(fd, (&raw const addr).cast::<libc::sockaddr>(), addr_len) };
        if rc == 0 {
            break;
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(code) if code == libc::EINTR => continue,
            // On Linux AF_UNIX sockets, EAGAIN/EWOULDBLOCK means the listen
            // backlog is full and no async connect was initiated; retry under
            // the shared deadline instead of polling an unconnected socket.
            Some(code) if code == libc::EAGAIN || code == libc::EWOULDBLOCK => {
                std::thread::sleep(Duration::from_millis((remaining_ms as u64).min(5)));
                continue;
            }
            Some(code) if code == libc::EINPROGRESS => {
                poll_fd_until(fd, libc::POLLOUT, deadline, "connecting to")?;
                let mut so_error: libc::c_int = 0;
                let mut opt_len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
                // SAFETY: `so_error` is a valid writable `c_int` matching `opt_len`.
                let gso = unsafe {
                    libc::getsockopt(
                        fd,
                        libc::SOL_SOCKET,
                        libc::SO_ERROR,
                        (&raw mut so_error).cast::<libc::c_void>(),
                        &raw mut opt_len,
                    )
                };
                if gso != 0 {
                    return Err(state::io(io::Error::last_os_error()));
                }
                if so_error != 0 {
                    let connect_err = io::Error::from_raw_os_error(so_error);
                    return Err(CandidateError::new(
                        "hack_vmm_control_unreachable",
                        format!("Cannot connect to hack-vmm control socket: {connect_err}"),
                    ));
                }
                break;
            }
            _ => {
                return Err(CandidateError::new(
                    "hack_vmm_control_unreachable",
                    format!("Cannot connect to hack-vmm control socket: {err}"),
                ));
            }
        }
    }

    Ok(UnixStream::from(owned_fd))
}

fn send_control_command(
    socket_path: &Path,
    json_line: &str,
    timeout: Duration,
) -> Result<ControlReply, CandidateError> {
    let deadline = Instant::now() + timeout;
    let mut stream = connect_unix_with_deadline(socket_path, deadline)?;
    let fd = stream.as_raw_fd();

    let payload = format!("{json_line}\n");
    let payload_bytes = payload.as_bytes();
    let mut written = 0;
    while written < payload_bytes.len() {
        remaining_poll_ms(deadline, "writing to")?;
        match stream.write(&payload_bytes[written..]) {
            Ok(0) => {
                return Err(CandidateError::new(
                    "hack_vmm_control_io",
                    "hack-vmm control socket closed while writing request.",
                ));
            }
            Ok(n) => written += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                poll_fd_until(fd, libc::POLLOUT, deadline, "writing to")?;
            }
            Err(error) => {
                return Err(CandidateError::new(
                    "hack_vmm_control_io",
                    format!("Failed writing request to hack-vmm control socket: {error}"),
                ));
            }
        }
    }

    let mut response = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        remaining_poll_ms(deadline, "reading from")?;
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                if response.len().saturating_add(read) > MAX_CONTROL_RESPONSE_BYTES {
                    return Err(CandidateError::new(
                        "hack_vmm_control_protocol",
                        format!(
                            "hack-vmm control socket reply exceeded {MAX_CONTROL_RESPONSE_BYTES} bytes."
                        ),
                    ));
                }
                response.extend_from_slice(&chunk[..read]);
                if response.contains(&b'\n') {
                    break;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                poll_fd_until(fd, libc::POLLIN, deadline, "reading from")?;
            }
            Err(error) => {
                return Err(CandidateError::new(
                    "hack_vmm_control_io",
                    format!("Failed reading reply from hack-vmm control socket: {error}"),
                ));
            }
        }
    }

    let line = response
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    if line.is_empty() {
        return Err(CandidateError::new(
            "hack_vmm_control_protocol",
            "hack-vmm control socket closed without sending a JSON reply.",
        ));
    }
    serde_json::from_slice(line).map_err(|error| {
        CandidateError::new(
            "hack_vmm_control_protocol",
            format!("Invalid JSON reply from hack-vmm control socket: {error}"),
        )
    })
}

fn bounded_stderr(stderr: &[u8]) -> String {
    String::from_utf8_lossy(&stderr[..stderr.len().min(4096)])
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(label: &str) -> Self {
            let root = crate::private_test_root(&crate::socket_test_parent(), label);
            Self(root)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_executable(path: &Path, script: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn test_candidate(root: &Path) -> Candidate {
        let mut candidate = Candidate::discover(root).unwrap();
        candidate.executable = root.join("bin/hack-native");
        candidate
    }

    #[test]
    fn vmm_backend_kind_parses_valid_values_and_rejects_invalid_ones() {
        assert_eq!(VmBackendKind::default(), VmBackendKind::HackVmm);
        assert_eq!(VmBackendKind::parse(None).unwrap(), VmBackendKind::HackVmm);
        assert_eq!(
            VmBackendKind::parse(Some("")).unwrap(),
            VmBackendKind::HackVmm
        );
        assert_eq!(
            VmBackendKind::parse(Some("hack-vmm")).unwrap(),
            VmBackendKind::HackVmm
        );
        assert_eq!(VmBackendKind::HackVmm.as_str(), "hack-vmm");

        for invalid in [
            "HACK-VMM",
            "hack_vmm",
            "legacy-vmm",
            "libkrun",
            " hack-vmm",
            "hack-vmm ",
            "invalid",
        ] {
            let err = VmBackendKind::parse(Some(invalid)).unwrap_err();
            assert_eq!(err.code, "invalid_vmm_backend", "for input {invalid:?}");
            assert!(err.message.contains("HACK_NATIVE_VMM"));
            assert!(err.message.contains("refusing silent fallback"));
        }
    }

    #[test]
    fn fresh_home_resolves_bundled_libkrun_without_prepared_provider() {
        let root = TempRoot::new("vmm-bundled-libkrun");
        let candidate = test_candidate(root.path());
        assert!(!candidate.state_root.join("providers").exists());
        for relative in ["bin.vmm/assets/native", "assets/native"] {
            let native = root.path().join(relative);
            let binary = native.join("hack-vmm");
            write_executable(&binary, "#!/bin/sh\nexit 0\n");
            // Negative control: an executable-only bundle is still incomplete.
            assert_eq!(
                resolve_libkrun_library(&candidate, &binary, None).unwrap(),
                None
            );
            let library = native.join(libkrun_library_names()[0]);
            fs::write(&library, b"fixture-library-not-loadable").unwrap();
            assert_eq!(
                resolve_libkrun_library(&candidate, &binary, None).unwrap(),
                Some(library)
            );
        }
        assert!(!candidate.state_root.join("providers").exists());
    }

    #[test]
    fn hack_vmm_binary_resolution_prefers_override_then_staged_paths() {
        let root = TempRoot::new("vmm-resolve");
        let candidate = test_candidate(root.path());

        // Missing everywhere yields actionable error.
        let missing = HackVmmBackend::resolve_with_overrides(&candidate, None, None).unwrap_err();
        assert_eq!(missing.code, "hack_vmm_unavailable");

        // Relative or traversal override is rejected without fallback.
        let rel =
            HackVmmBackend::resolve_with_overrides(&candidate, Some("relative/hack-vmm"), None)
                .unwrap_err();
        assert_eq!(rel.code, "hack_vmm_binary_invalid");
        let traversal = HackVmmBackend::resolve_with_overrides(
            &candidate,
            Some("/tmp/../usr/bin/hack-vmm"),
            None,
        )
        .unwrap_err();
        assert_eq!(traversal.code, "hack_vmm_binary_invalid");
        let empty =
            HackVmmBackend::resolve_with_overrides(&candidate, Some("   "), None).unwrap_err();
        assert_eq!(empty.code, "hack_vmm_binary_invalid");

        // Checkout assets/native/hack-vmm discovery works when executable.
        let checkout_vmm = root.path().join("assets/native/hack-vmm");
        write_executable(&checkout_vmm, "#!/bin/sh\nexit 0\n");
        let resolved = HackVmmBackend::resolve_with_overrides(&candidate, None, None).unwrap();
        assert_eq!(resolved.binary(), checkout_vmm.as_path());

        // Sibling <bundle>.vmm/assets/native/hack-vmm (from build-native-candidate.sh --with-vmm)
        // takes precedence over checkout path.
        let sibling_bundle_vmm = root.path().join("bin.vmm/assets/native/hack-vmm");
        write_executable(&sibling_bundle_vmm, "#!/bin/sh\nexit 0\n");
        let resolved_bundle =
            HackVmmBackend::resolve_with_overrides(&candidate, None, None).unwrap();
        assert_eq!(resolved_bundle.binary(), sibling_bundle_vmm.as_path());

        // Sibling next to hack-native takes precedence over sibling .vmm bundle and checkout path.
        let sibling_vmm = root.path().join("bin/hack-vmm");
        write_executable(&sibling_vmm, "#!/bin/sh\nexit 0\n");
        let resolved_sibling =
            HackVmmBackend::resolve_with_overrides(&candidate, None, None).unwrap();
        assert_eq!(resolved_sibling.binary(), sibling_vmm.as_path());

        // Explicit HACK_VMM_BINARY override takes highest precedence.
        let custom_vmm = root.path().join("custom/hack-vmm");
        write_executable(&custom_vmm, "#!/bin/sh\nexit 0\n");
        let resolved_override = HackVmmBackend::resolve_with_overrides(
            &candidate,
            Some(custom_vmm.to_str().unwrap()),
            None,
        )
        .unwrap();
        assert_eq!(resolved_override.binary(), custom_vmm.as_path());

        // Non-executable staged binary is refused.
        let non_exec = root.path().join("custom/not-exec");
        fs::write(&non_exec, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).unwrap();
        let err = HackVmmBackend::resolve_with_overrides(
            &candidate,
            Some(non_exec.to_str().unwrap()),
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, "hack_vmm_binary_invalid");
    }

    #[test]
    fn hack_vmm_preflight_and_dry_run_with_stub_binary() {
        let root = TempRoot::new("vmm-stub-ok");
        let libkrun = root.path().join("lib/libkrun.dylib");
        fs::create_dir_all(libkrun.parent().unwrap()).unwrap();
        fs::write(&libkrun, b"stub-dylib").unwrap();

        let config = root.path().join("vm.json");
        fs::write(&config, b"{}").unwrap();

        let stub = root.path().join("hack-vmm");
        write_executable(
            &stub,
            r#"#!/bin/sh
case "$1" in
  version)
    printf '{"name":"hack-vmm","version":"0.1.0","protocol_version":2}\n'
    ;;
  inspect-abi)
    printf '{"library_path":"%s","required_present":2,"required_total":2,"optional_present":1,"optional_total":1,"all_required_present":true,"symbols":[{"name":"krun_create_ctx","required":true,"present":true},{"name":"krun_start_enter","required":true,"present":true},{"name":"krun_set_control_socket","required":false,"present":true}]}\n' "$3"
    ;;
  boot)
    printf '{"ready":true,"dry_run":true,"config_path":"%s","libkrun_path":"%s","all_required_symbols_present":true,"missing_required_symbols":[],"features":[],"initial_vcpus":2,"max_vcpus":4,"initial_memory_mib":2048,"max_memory_mib":6144,"disks":0,"shares":0,"vsock_bridges":0,"has_kernel":false,"has_initramfs":false}\n' "$3" "$5"
    ;;
  *)
    echo "unexpected command: $*" >&2
    exit 64
    ;;
esac
"#,
        );

        let backend = HackVmmBackend::from_paths(&stub, Some(libkrun.clone())).unwrap();
        assert_eq!(backend.kind(), VmBackendKind::HackVmm);

        let identity = backend.identity().unwrap();
        assert_eq!(identity.kind, VmBackendKind::HackVmm);
        assert_eq!(identity.version.as_deref(), Some("0.1.0"));
        assert_eq!(identity.protocol_version, Some(2));
        assert_eq!(identity.libkrun_path.as_deref(), Some(libkrun.as_path()));

        let report = backend.preflight().unwrap();
        assert!(report.ready);
        assert!(report.required_abi_present);
        assert!(report.missing_abi_symbols.is_empty());
        assert_eq!(report.optional_abi_symbols, vec!["krun_set_control_socket"]);

        let req = VmLaunchRequest::dry_run_config("pool-1", &config);
        let cmd = backend.launch_command(&req).unwrap();
        assert_eq!(cmd.program, stub);
        assert_eq!(
            cmd.args,
            vec![
                "boot",
                "--config",
                config.to_str().unwrap(),
                "--libkrun",
                libkrun.to_str().unwrap(),
                "--dry-run",
                "--json"
            ]
        );
        let output = backend.launch(&req).unwrap();
        assert!(output.contains("\"ready\":true"));
    }

    #[test]
    fn hack_vmm_preflight_caches_ready_report_and_invalidates_on_file_change() {
        let root = TempRoot::new("vmm-preflight-cache");
        let libkrun = root.path().join("lib/libkrun.dylib");
        fs::create_dir_all(libkrun.parent().unwrap()).unwrap();
        fs::write(&libkrun, b"stub-dylib-v1").unwrap();

        let count_file = root.path().join("invocations.log");
        let stub = root.path().join("hack-vmm");
        write_executable(
            &stub,
            &format!(
                r#"#!/bin/sh
printf '%s\n' "$1" >> "{}"
case "$1" in
  version)
    printf '{{"name":"hack-vmm","version":"0.1.0","protocol_version":2}}\n'
    ;;
  inspect-abi)
    printf '{{"library_path":"%s","required_present":1,"required_total":1,"optional_present":0,"optional_total":0,"all_required_present":true,"symbols":[{{"name":"krun_create_ctx","required":true,"present":true}}]}}\n' "$3"
    ;;
esac
"#,
                count_file.display()
            ),
        );

        let backend = HackVmmBackend::from_paths(&stub, Some(libkrun.clone())).unwrap();
        let first = backend.preflight().unwrap();
        assert!(first.ready);
        let calls_after_first = fs::read_to_string(&count_file).unwrap().lines().count();
        assert_eq!(calls_after_first, 2);

        // Second call with unchanged binary + libkrun hits the in-process stat cache.
        let second = backend.preflight().unwrap();
        assert_eq!(second, first);
        let calls_after_second = fs::read_to_string(&count_file).unwrap().lines().count();
        assert_eq!(calls_after_second, 2);

        // Replacing libkrun invalidates the cache key and re-runs preflight.
        let replacement = root.path().join("lib/libkrun.dylib.new");
        fs::write(&replacement, b"stub-dylib-v2-updated").unwrap();
        fs::rename(&replacement, &libkrun).unwrap();
        let third = backend.preflight().unwrap();
        assert!(third.ready);
        let calls_after_third = fs::read_to_string(&count_file).unwrap().lines().count();
        assert_eq!(calls_after_third, 4);
    }

    #[test]
    fn hack_vmm_reports_missing_libkrun_and_missing_abi_symbols_explicitly() {
        let root = TempRoot::new("vmm-stub-err");
        let stub = root.path().join("hack-vmm");
        write_executable(
            &stub,
            r#"#!/bin/sh
case "$1" in
  version)
    printf '{"name":"hack-vmm","version":"0.1.0","protocol_version":2}\n'
    ;;
  inspect-abi)
    printf '{"library_path":"%s","required_present":1,"required_total":2,"optional_present":0,"optional_total":1,"all_required_present":false,"symbols":[{"name":"krun_create_ctx","required":true,"present":true},{"name":"krun_start_enter","required":true,"present":false}]}\n' "$3"
    exit 2
    ;;
  boot)
    printf '{"ready":false,"dry_run":true,"missing_required_symbols":["krun_start_enter"]}\n'
    exit 2
    ;;
esac
"#,
        );

        // Missing libkrun gives explicit error.
        let without_lib = HackVmmBackend::from_paths(&stub, None).unwrap();
        let err = without_lib.preflight().unwrap_err();
        assert_eq!(err.code, "hack_vmm_libkrun_missing");

        // Missing ABI symbol returns ready=false with exact symbol names.
        let libkrun = root.path().join("libkrun.dylib");
        fs::write(&libkrun, b"stub").unwrap();
        let with_lib = HackVmmBackend::from_paths(&stub, Some(libkrun)).unwrap();
        let report = with_lib.preflight().unwrap();
        assert!(!report.ready);
        assert!(!report.required_abi_present);
        assert_eq!(report.missing_abi_symbols, vec!["krun_start_enter"]);
        assert!(
            report
                .detail
                .as_deref()
                .unwrap_or_default()
                .contains("krun_start_enter")
        );

        let config = root.path().join("vm.json");
        fs::write(&config, b"{}").unwrap();
        let dry_err = with_lib
            .launch(&VmLaunchRequest::dry_run_config("pool-1", &config))
            .unwrap_err();
        assert_eq!(dry_err.code, "hack_vmm_not_ready");
        assert!(dry_err.message.contains("krun_start_enter"));
    }

    #[test]
    fn hack_vmm_rejects_protocol_v1_or_malformed_version_output() {
        let root = TempRoot::new("vmm-proto");
        let old_stub = root.path().join("hack-vmm-v1");
        write_executable(
            &old_stub,
            "#!/bin/sh\nprintf '{\"name\":\"hack-vmm\",\"version\":\"0.0.1\",\"protocol_version\":1}\\n'\n",
        );
        let backend = HackVmmBackend::from_paths(&old_stub, None).unwrap();
        let err = backend.identity().unwrap_err();
        assert_eq!(err.code, "hack_vmm_protocol");
        assert!(err.message.contains("protocol v1"));

        let bad_stub = root.path().join("hack-vmm-bad");
        write_executable(&bad_stub, "#!/bin/sh\nprintf 'not-json\\n'\n");
        let bad_backend = HackVmmBackend::from_paths(&bad_stub, None).unwrap();
        assert_eq!(
            bad_backend.identity().unwrap_err().code,
            "hack_vmm_protocol"
        );
    }

    #[test]
    fn hack_vmm_health_probes_control_socket_and_stop_refuses_missing_identity() {
        let sock_parent = crate::socket_test_parent();
        let sock_path = sock_parent.join(format!(
            "vmm-ctrl-{}-{}.sock",
            std::process::id(),
            crate::next_test_scratch()
        ));
        let listener = UnixListener::bind(&sock_path).unwrap();
        let pause_seen = Arc::new(AtomicBool::new(false));
        let pause_seen_server = Arc::clone(&pause_seen);

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line.contains("query_memory") {
                stream
                    .write_all(b"{\"ok\":true,\"status\":\"ok\",\"memory_mib\":1536}\n")
                    .unwrap();
            } else if line.contains("pause") {
                pause_seen_server.store(true, Ordering::SeqCst);
                stream
                    .write_all(b"{\"ok\":true,\"status\":\"paused\"}\n")
                    .unwrap();
            }
        });

        let root = TempRoot::new("vmm-ctrl");
        let stub = root.path().join("hack-vmm");
        write_executable(&stub, "#!/bin/sh\nexit 0\n");
        let backend = HackVmmBackend::from_paths(&stub, None)
            .unwrap()
            .with_control_timeout(Duration::from_secs(2));

        let health = backend.health(None, Some(&sock_path)).unwrap();
        assert_eq!(health.state, VmLifecycleState::Running);
        assert_eq!(health.guest_memory_mib, Some(1536));
        server.join().unwrap();

        // Now bind a listener that must never receive any pause command when
        // `process: None` is passed to `stop`.
        let _ = fs::remove_file(&sock_path);
        let guard_listener = UnixListener::bind(&sock_path).unwrap();
        guard_listener.set_nonblocking(true).unwrap();

        let err = backend
            .stop(&VmStopRequest {
                machine: "pool-1".to_owned(),
                process: None,
                control_socket: Some(sock_path.clone()),
                timeout: Duration::from_secs(2),
            })
            .unwrap_err();
        assert_eq!(err.code, "hack_vmm_identity_missing");
        assert!(matches!(
            guard_listener.accept(),
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock
        ));
        assert!(!pause_seen.load(Ordering::SeqCst));
        let _ = fs::remove_file(&sock_path);
    }

    #[test]
    fn hack_vmm_rejects_live_non_dry_run_launch_in_stage1_and_sets_platform_loader_env() {
        let root = TempRoot::new("vmm-live-refuse");
        let libkrun = root.path().join("lib/libkrun.so");
        fs::create_dir_all(libkrun.parent().unwrap()).unwrap();
        fs::write(&libkrun, b"stub-lib").unwrap();
        let config = root.path().join("vm.json");
        fs::write(&config, b"{}").unwrap();
        let console_log = root.path().join("console.log");

        // Stub fails loudly if ever executed during non-dry-run launch.
        let stub = root.path().join("hack-vmm");
        write_executable(&stub, "#!/bin/sh\necho SHOULD_NOT_RUN >&2\nexit 99\n");
        let backend = HackVmmBackend::from_paths(&stub, Some(libkrun.clone())).unwrap();

        let live_req = VmLaunchRequest {
            machine: "pool-1".to_owned(),
            config_path: Some(config.clone()),
            console_log: Some(console_log.clone()),
            dry_run: false,
            timeout: Duration::from_secs(5),
        };
        let cmd = backend.launch_command(&live_req).unwrap();
        assert!(!cmd.args.iter().any(|arg| arg == "--timeout-ms"));
        assert!(cmd.args.iter().any(|arg| arg == "--console-log"));
        assert!(cmd.env.iter().any(|(k, v)| k == library_path_env_var()
            && v == &libkrun.parent().unwrap().display().to_string()));

        let err = backend.launch(&live_req).unwrap_err();
        assert_eq!(err.code, "hack_vmm_stage1_preflight_only");
    }

    #[test]
    fn hack_vmm_control_socket_times_out_stalled_peer_under_single_deadline() {
        let sock_parent = crate::socket_test_parent();
        let sock_path = sock_parent.join(format!(
            "vmm-stall-{}-{}.sock",
            std::process::id(),
            crate::next_test_scratch()
        ));
        let listener = UnixListener::bind(&sock_path).unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let done_server = Arc::clone(&done);
        let server = std::thread::spawn(move || {
            let (_stream, _) = listener.accept().unwrap();
            // Hold the connection open without sending any reply until the
            // client has timed out and released us.
            let limit = Instant::now() + Duration::from_secs(3);
            while !done_server.load(Ordering::SeqCst) && Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(10));
            }
        });

        let started = Instant::now();
        let err = send_control_command(
            &sock_path,
            r#"{"op":"query_memory"}"#,
            Duration::from_millis(120),
        )
        .unwrap_err();
        let elapsed = started.elapsed();

        done.store(true, Ordering::SeqCst);
        server.join().unwrap();
        let _ = fs::remove_file(&sock_path);

        assert_eq!(err.code, "hack_vmm_control_timeout");
        assert!(
            elapsed < Duration::from_secs(1),
            "stalled control exchange took too long: {elapsed:?}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn stop_refuses_mismatched_and_unretained_live_process_without_pausing_or_signaling() {
        let root = TempRoot::new("vmm-id-refuse");
        let stub = root.path().join("hack-vmm");
        write_executable(&stub, "#!/bin/sh\nexit 0\n");
        let backend = HackVmmBackend::from_paths(&stub, None).unwrap();

        let sock_parent = crate::socket_test_parent();
        let sock_path = sock_parent.join(format!(
            "vmm-refuse-{}-{}.sock",
            std::process::id(),
            crate::next_test_scratch()
        ));
        let guard_listener = UnixListener::bind(&sock_path).unwrap();
        guard_listener.set_nonblocking(true).unwrap();

        // 1. Live PID with forged identity: hack-vmm stop refuses with
        // process_identity_mismatch and never connects to control_socket.
        let pid = i32::try_from(std::process::id()).unwrap();
        let forged = identity::ProcessIdentity {
            pid,
            start_micros: 1,
            uid: unsafe { libc::geteuid() },
            executable: stub.clone(),
            linux_boot_id: None,
            linux_pid_ns_ino: None,
            linux_pidfs_ino: None,
        };
        let err = backend
            .stop(&VmStopRequest {
                machine: "pool-1".to_owned(),
                process: Some(forged.clone()),
                control_socket: Some(sock_path.clone()),
                timeout: Duration::from_secs(1),
            })
            .unwrap_err();
        assert_eq!(err.code, "process_identity_mismatch");
        assert!(matches!(
            guard_listener.accept(),
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock
        ));

        // 2. Even a verified live process identity on Stage 1 hack-vmm refuses
        // unretained numeric kill / unauthenticated pause cleanly.
        let real_self = identity::observe(pid).unwrap();
        let self_backend = HackVmmBackend::from_paths(&real_self.executable, None).unwrap();
        let stage1_err = self_backend
            .stop(&VmStopRequest {
                machine: "pool-1".to_owned(),
                process: Some(real_self),
                control_socket: Some(sock_path.clone()),
                timeout: Duration::from_secs(1),
            })
            .unwrap_err();
        assert_eq!(stage1_err.code, "hack_vmm_stage1_stop_unsupported");
        assert!(matches!(
            guard_listener.accept(),
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock
        ));
        let _ = fs::remove_file(&sock_path);
    }

    #[test]
    fn hack_vmm_control_socket_times_out_trickling_peer_under_single_deadline() {
        let sock_parent = crate::socket_test_parent();
        let sock_path = sock_parent.join(format!(
            "vmm-trickle-{}-{}.sock",
            std::process::id(),
            crate::next_test_scratch()
        ));
        let listener = UnixListener::bind(&sock_path).unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let done_server = Arc::clone(&done);
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_buf = [0_u8; 256];
            let _ = stream.read(&mut req_buf);
            let limit = Instant::now() + Duration::from_secs(3);
            while !done_server.load(Ordering::SeqCst) && Instant::now() < limit {
                if stream.write_all(b" ").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });

        let started = Instant::now();
        let err = send_control_command(
            &sock_path,
            r#"{"op":"query_memory"}"#,
            Duration::from_millis(120),
        )
        .unwrap_err();
        let elapsed = started.elapsed();

        done.store(true, Ordering::SeqCst);
        server.join().unwrap();
        let _ = fs::remove_file(&sock_path);

        assert_eq!(err.code, "hack_vmm_control_timeout");
        assert!(
            elapsed < Duration::from_secs(1),
            "trickling control exchange took too long: {elapsed:?}"
        );
    }

    #[test]
    fn resolve_libkrun_library_falls_back_to_legacy_smolvm_tree() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "hack-vmm-legacy-libkrun-{}-{}",
            std::process::id(),
            crate::next_test_scratch()
        ));
        fs::create_dir_all(&root).unwrap();
        let candidate = Candidate::discover(&root).unwrap();
        let binary = root.join("bin/hack-vmm");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(&binary, b"bin").unwrap();

        assert_eq!(
            resolve_libkrun_library(&candidate, &binary, None).unwrap(),
            None
        );

        let legacy_lib = super::super::artifact::legacy_smolvm_root(&candidate)
            .join("lib")
            .join(libkrun_library_names()[0]);
        fs::create_dir_all(legacy_lib.parent().unwrap()).unwrap();
        fs::write(&legacy_lib, b"fake-libkrun").unwrap();

        assert_eq!(
            resolve_libkrun_library(&candidate, &binary, None).unwrap(),
            Some(legacy_lib)
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
