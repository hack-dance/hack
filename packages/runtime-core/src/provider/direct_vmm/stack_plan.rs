//! Compose-to-`hack-vmm stack` eligibility classifier and manifest compiler.
//!
//! Compiles eligible OCI Compose service graphs into a deterministic per-project
//! `DirectVmmStackManifest` (deduplicated EROFS disks, virtiofs bind mounts, topological
//! `depends_on` ordering, and `AF_VSOCK` port forward mappings ready for Hack's local
//! `.hack` HTTPS Caddy publisher).

use super::image_ingest::{OciImageDefaults, StackImagePlan};
use crate::CandidateError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Whether a Compose project can run directly on per-project EROFS `hack-vmm` (zero `dockerd`)
/// or requires the `hack-vmm` BuildKit/engine pool (still zero `smolvm`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum DirectVmmEligibility {
    Eligible,
    FallbackToHackVmmPool { reasons: Vec<String> },
}

/// Host TCP loopback -> guest container TCP port mapping bridged over `AF_VSOCK`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortForwardMapping {
    pub host_port: u16,
    pub guest_port: u16,
}

/// Host directory shared into the per-project microVM via `virtiofs`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShareMountSpec {
    pub tag: String,
    pub host_path: String,
    pub guest_path: String,
    #[serde(rename = "readonly", alias = "read_only")]
    pub read_only: bool,
    /// Set for host-edited source: `hack-vmm` reports edits under `host_path` to guest file
    /// watchers, with skip rules read from and relative to this directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hot_reload_root: Option<String>,
}

/// Per-container directory bind mount from a mounted guest share into the container rootfs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServiceMountSpec {
    pub source: String,
    pub target: String,
    #[serde(default, rename = "readonly", alias = "read_only")]
    pub read_only: bool,
}

/// Optional Compose-compatible healthcheck timing applied to `health_exec_argv` or
/// `health_http_path`.
///
/// When omitted (`None` on a service), `hack-vmm` retains legacy fast-polling defaults
/// (`ContainerWaitReady` 20 ms interval / 2 s per-probe cap for exec; 50 ms / 500 ms for HTTP;
/// bounded only by the outer `stack up`/`restart` timeout). When present (`Some`), omitted inner
/// fields use Docker/Compose defaults (`timeout_ms = 30_000`, `interval_ms = 30_000`,
/// `retries = 3`, `start_period_ms = 0`, and `start_interval_ms = 5_000` when
/// `start_period_ms > 0`). The first probe waits one initial interval (`start_interval`
/// inside `start_period`, else `interval_ms`). Exec probes with custom `health_timing`
/// require guest `CAP_CONTAINER_HEALTH_TIMING`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServiceHealthTiming {
    /// Per-probe execution timeout in milliseconds (`50..=600_000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Delay before the first probe (when `start_period_ms == 0`) and between consecutive probes
    /// in milliseconds (`10..=600_000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_ms: Option<u64>,
    /// Consecutive post-`start_period_ms` failures before marking unhealthy (`1..=100`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retries: Option<u32>,
    /// Initial grace window in milliseconds (`0..=600_000`) where failed probes do not consume
    /// retries (a passing probe still marks healthy immediately).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_period_ms: Option<u64>,
    /// Optional probe interval in milliseconds (`10..=600_000`) used while inside
    /// `start_period_ms` (requires `start_period_ms > 0`; defaults to `5_000` ms when omitted
    /// with a positive `start_period_ms`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_interval_ms: Option<u64>,
}

/// Native plans distinguish route availability from an explicit health check.
/// Keep the original bare path representation for standalone stack manifests.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StackHttpProbe {
    /// GET / for a routed service with no authored HTTP health check.
    Route(String),
    /// The project's explicit HTTP health endpoint.
    Health(String),
    /// A pre-policy or standalone stack probe with its original semantics.
    #[serde(untagged)]
    Legacy(String),
}

/// High-level Compose service specification evaluated for direct `hack-vmm` execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirectVmmServiceSpec {
    pub id: String,
    pub image_ref: String,
    #[serde(default)]
    pub requires_build: bool,
    #[serde(default)]
    pub privileged: bool,
    /// Explicit fully resolved command vector. When empty, `compile_stack_manifest` derives
    /// `argv` from `entrypoint` / `command` overlaid onto verified OCI `defaults.entrypoint`
    /// and `defaults.cmd` from [`StackImagePlan`].
    #[serde(default)]
    pub argv: Vec<String>,
    /// Optional Compose `entrypoint` override (replaces OCI `Entrypoint` and clears OCI `Cmd`
    /// unless `command` is also provided).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<Vec<String>>,
    /// Optional Compose `command` override (replaces OCI `Cmd` while keeping OCI `Entrypoint`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    #[serde(default)]
    pub env: Vec<String>,
    /// Optional Compose working directory override. Empty string inherits OCI `defaults.working_dir`
    /// (falling back to `"/"`).
    #[serde(default)]
    pub workdir: String,
    /// Optional Compose non-root user specification (e.g. `"70:70"` or `"postgres"`).
    /// Explicit root (`"0"` / `"root"`) is ineligible for direct unprivileged execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default = "default_service_memory_mib")]
    pub memory_max_mib: u32,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub ports: Vec<PortForwardMapping>,
    #[serde(default)]
    pub health_http_path: Option<StackHttpProbe>,
    #[serde(default)]
    pub health_exec_argv: Option<Vec<String>>,
    /// Optional Compose healthcheck timing (`timeout_ms`, `interval_ms`, `retries`,
    /// `start_period_ms`, `start_interval_ms`). Omit (`None`) for legacy fast-polling defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_timing: Option<ServiceHealthTiming>,
    #[serde(default)]
    pub wait_for_exit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_signal: Option<String>,
    /// Explicit graceful stop interval. Omitted services use the VMM default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_grace_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub init: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<ServiceMountSpec>,
    /// Optional additional loopback `/etc/hosts` aliases (`127.0.0.1 <alias>`) added alongside
    /// automatic stack sibling service names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_hosts: Vec<String>,
}

fn default_service_memory_mib() -> u32 {
    512
}

/// Disk entry serialized directly into `hack-vmm stack` manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StackDiskSpec {
    pub id: String,
    pub path: String,
    pub format: String,
    pub read_only: bool,
}

/// Compiled service entry inside `DirectVmmStackManifest`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompiledStackService {
    pub id: String,
    pub erofs_devices: Vec<String>,
    pub argv: Vec<String>,
    pub env: Vec<String>,
    pub workdir: String,
    pub memory_max_mib: u32,
    pub depends_on: Vec<String>,
    pub ports: Vec<PortForwardMapping>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_http_path: Option<StackHttpProbe>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_exec_argv: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_timing: Option<ServiceHealthTiming>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wait_for_exit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_signal: Option<String>,
    /// Explicit graceful stop interval. Omitted services use the VMM default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_grace_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub init: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<ServiceMountSpec>,
    /// Optional non-root user specification (`uid`, `uid:gid`, `name`, or `name:group`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Optional explicit extra loopback `/etc/hosts` aliases (`extra_hosts`).
    ///
    /// Automatic sibling service names are added by `hack-vmm` after negotiating
    /// `CAP_CONTAINER_CONFIG`, keeping compiled manifests without explicit `extra_hosts` or `user`
    /// compatible with legacy guest agents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<String>,
}

/// Complete per-project manifest consumed by `hack-vmm stack up --manifest <path>`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirectVmmStackManifest {
    #[serde(rename = "name", alias = "project_name")]
    pub project_name: String,
    #[serde(rename = "cpus", alias = "vcpus")]
    pub vcpus: u32,
    pub memory_mib: u32,
    #[serde(
        rename = "rootfs",
        alias = "rootfs_dir",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub rootfs_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    pub disks: Vec<StackDiskSpec>,
    pub shares: Vec<ShareMountSpec>,
    pub services: Vec<CompiledStackService>,
}

impl DirectVmmStackManifest {
    /// Configure an explicit pinned `hack-vm-agent` ELF path on this manifest (for agent-only
    /// initramfs boot without a pre-staged `rootfs` directory).
    pub fn with_agent(mut self, agent_path: &Path) -> Self {
        self.agent = Some(agent_path.display().to_string());
        if self
            .rootfs_dir
            .as_deref()
            .is_some_and(|dir| dir.trim().is_empty())
        {
            self.rootfs_dir = None;
        }
        self
    }

    /// Clear `rootfs_dir` and set `agent` so `hack-vmm stack up` boots strictly from the
    /// verified bundled `hack-vm-agent` ELF.
    pub fn with_agent_only(mut self, agent_path: &Path) -> Self {
        self.rootfs_dir = None;
        self.agent = Some(agent_path.display().to_string());
        self
    }
}

/// Returns `true` if `raw` explicitly requests root UID 0 or GID 0 (e.g. `"0"`, `"root"`,
/// `"0:1000"`, `"1000:0"`, `"root:users"`).
pub(crate) fn user_spec_requests_root(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let (user_part, group_part) = match trimmed.split_once(':') {
        Some((u, g)) => (u.trim(), Some(g.trim())),
        None => (trimmed, None),
    };
    let is_root_token = |tok: &str| {
        tok.eq_ignore_ascii_case("root")
            || (tok.bytes().all(|b| b.is_ascii_digit()) && tok.parse::<u32>() == Ok(0))
    };
    is_root_token(user_part) || group_part.is_some_and(is_root_token)
}

fn is_valid_nonroot_user_token(tok: &str) -> bool {
    if tok.is_empty() || tok.len() > 63 || tok.eq_ignore_ascii_case("root") {
        return false;
    }
    if tok.bytes().all(|b| b.is_ascii_digit()) {
        // Reject both 0 (root) and u32::MAX (Linux setresuid/setresgid unchanged-credential sentinel -1).
        return tok.parse::<u32>().is_ok_and(|id| id > 0 && id < u32::MAX);
    }
    let first = tok.as_bytes()[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    tok.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn is_valid_nonroot_user_spec(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > 128 {
        return false;
    }
    match raw.split_once(':') {
        Some((u, g)) => {
            !g.contains(':') && is_valid_nonroot_user_token(u) && is_valid_nonroot_user_token(g)
        }
        None => is_valid_nonroot_user_token(raw),
    }
}

fn is_valid_host_alias(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

fn resolve_service_user(
    svc: &DirectVmmServiceSpec,
    defaults: Option<&OciImageDefaults>,
) -> Result<Option<String>, String> {
    if let Some(raw) = svc.user.as_deref() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        if user_spec_requests_root(trimmed) {
            return Err(format!(
                "service '{}' explicitly requests root user '{trimmed}' (direct containers run unprivileged)",
                svc.id
            ));
        }
        if !is_valid_nonroot_user_spec(trimmed) {
            return Err(format!(
                "service '{}' specifies invalid user '{trimmed}'",
                svc.id
            ));
        }
        return Ok(Some(trimmed.to_owned()));
    }
    if let Some(raw) = defaults.and_then(|d| d.user.as_deref()) {
        let trimmed = raw.trim();
        if trimmed.is_empty() || user_spec_requests_root(trimmed) {
            // Stock images with empty or root OCI User default to hardened unprivileged 65534:65534.
            return Ok(None);
        }
        if !is_valid_nonroot_user_spec(trimmed) {
            return Err(format!(
                "service '{}' image declares invalid OCI User '{trimmed}'",
                svc.id
            ));
        }
        return Ok(Some(trimmed.to_owned()));
    }
    Ok(None)
}

fn resolve_service_hosts(
    services: &[DirectVmmServiceSpec],
    svc: &DirectVmmServiceSpec,
) -> Result<Vec<String>, String> {
    let mut effective_hosts: Vec<String> = Vec::new();
    let mut push_effective = |candidate: &str| {
        if is_valid_host_alias(candidate)
            && !effective_hosts
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(candidate))
        {
            effective_hosts.push(candidate.to_owned());
        }
    };
    for sibling in services {
        push_effective(&sibling.id);
    }
    let mut explicit_hosts: Vec<String> = Vec::with_capacity(svc.extra_hosts.len());
    for (idx, extra) in svc.extra_hosts.iter().enumerate() {
        if !is_valid_host_alias(extra) {
            return Err(format!(
                "service '{}' specifies invalid extra_hosts alias '{extra}'",
                svc.id
            ));
        }
        if svc.extra_hosts[..idx]
            .iter()
            .any(|prev| prev.eq_ignore_ascii_case(extra))
        {
            return Err(format!(
                "service '{}' specifies duplicate extra_hosts alias '{extra}'",
                svc.id
            ));
        }
        push_effective(extra);
        explicit_hosts.push(extra.clone());
    }
    if effective_hosts.len() > 64 {
        return Err(format!(
            "service '{}' effective host aliases ({}) exceed maximum of 64",
            svc.id,
            effective_hosts.len()
        ));
    }
    if !explicit_hosts.is_empty()
        && svc
            .mounts
            .iter()
            .any(|m| m.target == "/etc" || m.target == "/etc/hosts")
    {
        return Err(format!(
            "service '{}' bind mount targeting '/etc' conflicts with explicit extra_hosts aliases",
            svc.id
        ));
    }
    // Emit only explicit `extra_hosts` so manifests without explicit host overrides remain
    // compatible with legacy guest agents lacking `CAP_CONTAINER_CONFIG`; `hack-vmm` adds
    // automatic sibling service names once `CAP_CONTAINER_CONFIG` is negotiated.
    Ok(explicit_hosts)
}

/// Canonicalize an OCI or Compose stop signal name/number into the exact signal names accepted by
/// `hack-vmm` (`SIGTERM`, `SIGINT`, `SIGQUIT`, `SIGHUP`, `SIGUSR1`, `SIGUSR2`).
pub(crate) fn canonical_oci_stop_signal(raw: &str) -> Option<&'static str> {
    let upper = raw.trim().to_ascii_uppercase();
    match upper.as_str() {
        "SIGTERM" | "TERM" | "15" => Some("SIGTERM"),
        "SIGINT" | "INT" | "2" => Some("SIGINT"),
        "SIGQUIT" | "QUIT" | "3" => Some("SIGQUIT"),
        "SIGHUP" | "HUP" | "1" => Some("SIGHUP"),
        "SIGUSR1" | "USR1" | "10" => Some("SIGUSR1"),
        "SIGUSR2" | "USR2" | "12" => Some("SIGUSR2"),
        _ => None,
    }
}

/// Resolve effective container `argv` by applying Compose `argv` / `entrypoint` / `command`
/// overrides on top of verified OCI `defaults` per Docker/OCI precedence rules.
fn resolve_service_argv(
    svc: &DirectVmmServiceSpec,
    defaults: Option<&OciImageDefaults>,
) -> Vec<String> {
    if !svc.argv.is_empty() {
        return svc.argv.clone();
    }
    let oci_entrypoint = defaults
        .map(|d| d.entrypoint.as_slice())
        .unwrap_or_default();
    let oci_cmd = defaults.map(|d| d.cmd.as_slice()).unwrap_or_default();

    let (effective_entry, effective_cmd): (&[String], &[String]) =
        match (&svc.entrypoint, &svc.command) {
            (Some(entry), Some(cmd)) => (entry.as_slice(), cmd.as_slice()),
            // OCI/Compose rule: overriding `entrypoint` clears the image's default `Cmd`.
            (Some(entry), None) => (entry.as_slice(), &[]),
            (None, Some(cmd)) => (oci_entrypoint, cmd.as_slice()),
            (None, None) => (oci_entrypoint, oci_cmd),
        };

    let mut combined = Vec::with_capacity(effective_entry.len() + effective_cmd.len());
    combined.extend(effective_entry.iter().cloned());
    combined.extend(effective_cmd.iter().cloned());
    combined
}

/// Merge OCI `defaults.env` with explicit Compose `svc.env` entries (`svc.env` overrides matching
/// keys; deterministic sorted output).
fn merge_service_env(
    svc_id: &str,
    svc_env: &[String],
    defaults: Option<&OciImageDefaults>,
) -> Result<Vec<String>, CandidateError> {
    let mut merged: BTreeMap<String, String> = defaults.map(|d| d.env.clone()).unwrap_or_default();
    for entry in svc_env {
        if entry.contains('\0') {
            return Err(CandidateError::new(
                "direct_vmm_invalid_env",
                format!("Service '{svc_id}' environment entry contains a NUL byte."),
            ));
        }
        let Some((key, value)) = entry.split_once('=') else {
            return Err(CandidateError::new(
                "direct_vmm_invalid_env",
                format!("Service '{svc_id}' environment entry must be in KEY=VALUE format."),
            ));
        };
        if key.is_empty() {
            return Err(CandidateError::new(
                "direct_vmm_invalid_env",
                format!("Service '{svc_id}' environment entry has an empty key."),
            ));
        }
        merged.insert(key.to_owned(), value.to_owned());
    }
    Ok(merged
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect())
}

fn resolve_service_workdir(
    svc: &DirectVmmServiceSpec,
    defaults: Option<&OciImageDefaults>,
) -> String {
    if !svc.workdir.trim().is_empty() {
        return svc.workdir.clone();
    }
    if let Some(dir) = defaults.and_then(|d| d.working_dir.as_deref()) {
        if !dir.trim().is_empty() {
            return dir.to_owned();
        }
    }
    "/".to_owned()
}

pub(crate) fn validate_service_health_timing(svc: &DirectVmmServiceSpec) -> Result<(), String> {
    const MIN_TIMEOUT_MS: u64 = 50;
    const MIN_INTERVAL_MS: u64 = 10;
    const MAX_DURATION_MS: u64 = 600_000;
    const MIN_RETRIES: u32 = 1;
    const MAX_RETRIES: u32 = 100;

    if matches!(&svc.health_http_path, Some(StackHttpProbe::Route(path)) if path != "/" || svc.health_timing.is_some() || svc.health_exec_argv.is_some())
    {
        return Err(format!(
            "service '{}' needs GET / without an explicit health check for inferred route readiness",
            svc.id
        ));
    }
    let Some(timing) = svc.health_timing.as_ref() else {
        return Ok(());
    };
    if svc.wait_for_exit {
        return Err(format!(
            "service '{}' cannot combine wait_for_exit with health_timing",
            svc.id
        ));
    }
    if svc.health_exec_argv.is_none() && svc.health_http_path.is_none() {
        return Err(format!(
            "service '{}' specifies health_timing without health_exec_argv or health_http_path",
            svc.id
        ));
    }
    if let Some(timeout_ms) = timing.timeout_ms {
        if !(MIN_TIMEOUT_MS..=MAX_DURATION_MS).contains(&timeout_ms) {
            return Err(format!(
                "service '{}' health_timing.timeout_ms ({timeout_ms}) must be in {MIN_TIMEOUT_MS}..={MAX_DURATION_MS}",
                svc.id
            ));
        }
    }
    if let Some(interval_ms) = timing.interval_ms {
        if !(MIN_INTERVAL_MS..=MAX_DURATION_MS).contains(&interval_ms) {
            return Err(format!(
                "service '{}' health_timing.interval_ms ({interval_ms}) must be in {MIN_INTERVAL_MS}..={MAX_DURATION_MS}",
                svc.id
            ));
        }
    }
    if let Some(retries) = timing.retries {
        if !(MIN_RETRIES..=MAX_RETRIES).contains(&retries) {
            return Err(format!(
                "service '{}' health_timing.retries ({retries}) must be in {MIN_RETRIES}..={MAX_RETRIES}",
                svc.id
            ));
        }
    }
    if let Some(start_period_ms) = timing.start_period_ms {
        if start_period_ms > MAX_DURATION_MS {
            return Err(format!(
                "service '{}' health_timing.start_period_ms ({start_period_ms}) must be in 0..={MAX_DURATION_MS}",
                svc.id
            ));
        }
    }
    if let Some(start_interval_ms) = timing.start_interval_ms {
        if !(MIN_INTERVAL_MS..=MAX_DURATION_MS).contains(&start_interval_ms) {
            return Err(format!(
                "service '{}' health_timing.start_interval_ms ({start_interval_ms}) must be in {MIN_INTERVAL_MS}..={MAX_DURATION_MS}",
                svc.id
            ));
        }
        if timing.start_period_ms.unwrap_or(0) == 0 {
            return Err(format!(
                "service '{}' health_timing.start_interval_ms requires a positive start_period_ms",
                svc.id
            ));
        }
    }
    Ok(())
}

fn resolve_service_stop_signal(
    svc: &DirectVmmServiceSpec,
    defaults: Option<&OciImageDefaults>,
) -> Result<Option<String>, String> {
    if svc
        .stop_grace_ms
        .is_some_and(|ms| ms > hack_vm_protocol::MAX_CONTAINER_GRACE_MS)
    {
        return Err(format!(
            "service '{}' exceeds the container stop grace limit",
            svc.id
        ));
    }
    if let Some(raw) = svc.stop_signal.as_deref() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        return canonical_oci_stop_signal(trimmed)
            .map(|sig| Some(sig.to_owned()))
            .ok_or_else(|| {
                format!(
                    "service '{}' specifies unsupported stop_signal '{trimmed}'",
                    svc.id
                )
            });
    }
    if let Some(raw) = defaults.and_then(|d| d.stop_signal.as_deref()) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return canonical_oci_stop_signal(trimmed)
                .map(|sig| Some(sig.to_owned()))
                .ok_or_else(|| {
                    format!(
                        "service '{}' image declares unsupported OCI StopSignal '{trimmed}'",
                        svc.id
                    )
                });
        }
    }
    Ok(None)
}

/// Classify whether a set of Compose services is eligible for direct zero-`dockerd`
/// EROFS execution on a per-project `hack-vmm` microVM (without inspecting OCI image defaults).
pub fn classify_project_eligibility(services: &[DirectVmmServiceSpec]) -> DirectVmmEligibility {
    classify_project_eligibility_inner(services, None)
}

/// Classify project eligibility using verified OCI image defaults from [`StackImagePlan`] so
/// services inheriting OCI `Entrypoint`/`Cmd` or `StopSignal` are accurately evaluated.
pub fn classify_project_eligibility_with_plan(
    services: &[DirectVmmServiceSpec],
    image_plan: &StackImagePlan,
) -> DirectVmmEligibility {
    classify_project_eligibility_inner(services, Some(image_plan))
}

fn classify_project_eligibility_inner(
    services: &[DirectVmmServiceSpec],
    image_plan: Option<&StackImagePlan>,
) -> DirectVmmEligibility {
    let mut reasons = Vec::new();
    if services.is_empty() {
        reasons.push("project defines zero services".to_owned());
    }
    let plan_defaults: BTreeMap<&str, Option<&OciImageDefaults>> = image_plan
        .map(|plan| {
            plan.images
                .iter()
                .map(|img| (img.image_ref.as_str(), img.defaults.as_ref()))
                .collect()
        })
        .unwrap_or_default();

    for svc in services {
        if svc.requires_build {
            reasons.push(format!(
                "service '{}' requires image build (BuildKit)",
                svc.id
            ));
        }
        if svc.privileged {
            reasons.push(format!("service '{}' requests privileged mode", svc.id));
        }
        if svc.image_ref.trim().is_empty() {
            reasons.push(format!("service '{}' has no OCI image reference", svc.id));
        }
        let defaults = plan_defaults.get(svc.image_ref.as_str()).copied().flatten();
        if let Err(reason) = resolve_service_user(svc, defaults) {
            reasons.push(reason);
        }
        if let Err(reason) = resolve_service_hosts(services, svc) {
            reasons.push(reason);
        }
        let resolved_argv = resolve_service_argv(svc, defaults);
        if resolved_argv.is_empty() {
            reasons.push(format!("service '{}' has no resolved command argv", svc.id));
        }
        if let Err(reason) = resolve_service_stop_signal(svc, defaults) {
            reasons.push(reason);
        }
        if let Err(reason) = validate_service_health_timing(svc) {
            reasons.push(reason);
        }
    }
    if reasons.is_empty() {
        DirectVmmEligibility::Eligible
    } else {
        DirectVmmEligibility::FallbackToHackVmmPool { reasons }
    }
}

/// Compile validated Compose services + a deduplicated `StackImagePlan` into a
/// `DirectVmmStackManifest` with verified acyclic `depends_on` ordering and merged OCI defaults.
///
/// Pass an empty `rootfs_dir` (`Path::new("")`) when using [`DirectVmmStackManifest::with_agent`]
/// for agent-only initramfs boot, or call [`compile_stack_manifest_with_agent`].
pub fn compile_stack_manifest(
    project_name: &str,
    vcpus: u32,
    memory_mib: u32,
    rootfs_dir: &Path,
    image_plan: &StackImagePlan,
    shares: Vec<ShareMountSpec>,
    services: &[DirectVmmServiceSpec],
) -> Result<DirectVmmStackManifest, CandidateError> {
    compile_stack_manifest_inner(
        project_name,
        vcpus,
        memory_mib,
        (!rootfs_dir.as_os_str().is_empty()).then(|| rootfs_dir.display().to_string()),
        None,
        image_plan,
        shares,
        services,
    )
}

/// Compile a `DirectVmmStackManifest` configured for agent-only initramfs boot using a verified
/// bundled `hack-vm-agent` ELF (with `rootfs_dir: None`).
#[allow(clippy::too_many_arguments)]
pub fn compile_stack_manifest_with_agent(
    project_name: &str,
    vcpus: u32,
    memory_mib: u32,
    agent_binary: &Path,
    image_plan: &StackImagePlan,
    shares: Vec<ShareMountSpec>,
    services: &[DirectVmmServiceSpec],
) -> Result<DirectVmmStackManifest, CandidateError> {
    if agent_binary.as_os_str().is_empty() {
        return Err(CandidateError::new(
            "direct_vmm_invalid_agent",
            "Agent binary path cannot be empty for agent-only direct-vmm manifest.",
        ));
    }
    compile_stack_manifest_inner(
        project_name,
        vcpus,
        memory_mib,
        None,
        Some(agent_binary.display().to_string()),
        image_plan,
        shares,
        services,
    )
}

#[allow(clippy::too_many_arguments)]
fn compile_stack_manifest_inner(
    project_name: &str,
    vcpus: u32,
    memory_mib: u32,
    rootfs_dir: Option<String>,
    agent: Option<String>,
    image_plan: &StackImagePlan,
    shares: Vec<ShareMountSpec>,
    services: &[DirectVmmServiceSpec],
) -> Result<DirectVmmStackManifest, CandidateError> {
    if let DirectVmmEligibility::FallbackToHackVmmPool { reasons } =
        classify_project_eligibility_with_plan(services, image_plan)
    {
        return Err(CandidateError::new(
            "direct_vmm_ineligible",
            format!(
                "Project is not eligible for direct EROFS hack-vmm stack: {}",
                reasons.join("; ")
            ),
        ));
    }

    let image_entries: BTreeMap<&str, (&[String], Option<&OciImageDefaults>)> = image_plan
        .images
        .iter()
        .map(|img| {
            (
                img.image_ref.as_str(),
                (img.erofs_devices.as_slice(), img.defaults.as_ref()),
            )
        })
        .collect();

    let mut seen_ids = BTreeSet::new();
    for svc in services {
        if !seen_ids.insert(svc.id.as_str()) {
            return Err(CandidateError::new(
                "direct_vmm_duplicate_service",
                format!("Duplicate service id '{}' in direct-vmm stack.", svc.id),
            ));
        }
    }

    // Validate dependencies and check for cycles via Kahn's topological sort.
    let order = topological_order(services)?;

    let mut compiled = Vec::with_capacity(services.len());
    let by_id: BTreeMap<&str, &DirectVmmServiceSpec> =
        services.iter().map(|s| (s.id.as_str(), s)).collect();
    for id in order {
        let svc = by_id[id.as_str()];
        let (devices, defaults) = image_entries.get(svc.image_ref.as_str()).ok_or_else(|| {
            CandidateError::new(
                "direct_vmm_missing_image_plan",
                format!(
                    "Image '{}' for service '{}' is missing from EROFS stack plan.",
                    svc.image_ref, svc.id
                ),
            )
        })?;
        let argv = resolve_service_argv(svc, *defaults);
        let env = merge_service_env(&svc.id, &svc.env, *defaults)?;
        let workdir = resolve_service_workdir(svc, *defaults);
        let stop_signal = resolve_service_stop_signal(svc, *defaults)
            .map_err(|reason| CandidateError::new("direct_vmm_invalid_stop_signal", reason))?;
        let user = resolve_service_user(svc, *defaults)
            .map_err(|reason| CandidateError::new("direct_vmm_invalid_user", reason))?;
        let hosts = resolve_service_hosts(services, svc)
            .map_err(|reason| CandidateError::new("direct_vmm_invalid_hosts", reason))?;
        validate_service_health_timing(svc)
            .map_err(|reason| CandidateError::new("direct_vmm_invalid_health_timing", reason))?;

        compiled.push(CompiledStackService {
            id: svc.id.clone(),
            erofs_devices: devices.to_vec(),
            argv,
            env,
            workdir,
            memory_max_mib: svc.memory_max_mib,
            depends_on: svc.depends_on.clone(),
            ports: svc.ports.clone(),
            health_http_path: svc.health_http_path.clone(),
            health_exec_argv: svc.health_exec_argv.clone(),
            health_timing: svc.health_timing.clone(),
            wait_for_exit: svc.wait_for_exit,
            stop_signal,
            stop_grace_ms: svc.stop_grace_ms,
            init: svc.init,
            mounts: svc.mounts.clone(),
            user,
            hosts,
        });
    }

    let disks = image_plan
        .disks
        .iter()
        .map(|d| StackDiskSpec {
            id: d.id.clone(),
            path: d.path.clone(),
            format: d.format.clone(),
            read_only: d.read_only,
        })
        .collect();

    Ok(DirectVmmStackManifest {
        project_name: project_name.to_owned(),
        vcpus: vcpus.max(1),
        memory_mib: memory_mib.max(256),
        rootfs_dir,
        agent,
        disks,
        shares,
        services: compiled,
    })
}

fn topological_order(services: &[DirectVmmServiceSpec]) -> Result<Vec<String>, CandidateError> {
    let ids: BTreeSet<&str> = services.iter().map(|s| s.id.as_str()).collect();
    let mut indegree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();

    for svc in services {
        indegree.insert(svc.id.as_str(), 0);
    }
    for svc in services {
        for dep in &svc.depends_on {
            if !ids.contains(dep.as_str()) {
                return Err(CandidateError::new(
                    "direct_vmm_unknown_dependency",
                    format!("Service '{}' depends on unknown service '{}'.", svc.id, dep),
                ));
            }
            if dep == &svc.id {
                return Err(CandidateError::new(
                    "direct_vmm_dependency_cycle",
                    format!("Service '{}' cannot depend on itself.", svc.id),
                ));
            }
            *indegree.get_mut(svc.id.as_str()).unwrap() += 1;
            dependents
                .entry(dep.as_str())
                .or_default()
                .push(svc.id.as_str());
        }
    }

    let mut ready: BTreeSet<&str> = indegree
        .iter()
        .filter_map(|(&id, &deg)| (deg == 0).then_some(id))
        .collect();
    let mut result = Vec::with_capacity(services.len());
    while let Some(next) = ready.pop_first() {
        result.push(next.to_owned());
        if let Some(children) = dependents.get(next) {
            for &child in children {
                let deg = indegree.get_mut(child).unwrap();
                *deg -= 1;
                if *deg == 0 {
                    ready.insert(child);
                }
            }
        }
    }
    if result.len() != services.len() {
        return Err(CandidateError::new(
            "direct_vmm_dependency_cycle",
            "Cyclic depends_on graph detected in direct-vmm stack.",
        ));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::direct_vmm::image_ingest::{PlannedErofsDisk, PlannedStackImage};

    fn sample_plan() -> StackImagePlan {
        StackImagePlan {
            block_size: "4k".to_owned(),
            unique_layer_count: 2,
            total_layer_references: 3,
            deduplicated_layers_saved: 1,
            total_erofs_bytes: 2048,
            deduplicated_bytes_saved: 1024,
            disks: vec![
                PlannedErofsDisk {
                    id: "layer-0".to_owned(),
                    path: "/tmp/base.erofs".to_owned(),
                    format: "raw".to_owned(),
                    read_only: true,
                    guest_device: "/dev/vda".to_owned(),
                    diff_id: "sha256:aaa".to_owned(),
                    erofs_sha256: "sha256:bbb".to_owned(),
                    erofs_bytes: 1024,
                },
                PlannedErofsDisk {
                    id: "layer-1".to_owned(),
                    path: "/tmp/app.erofs".to_owned(),
                    format: "raw".to_owned(),
                    read_only: true,
                    guest_device: "/dev/vdb".to_owned(),
                    diff_id: "sha256:ccc".to_owned(),
                    erofs_sha256: "sha256:ddd".to_owned(),
                    erofs_bytes: 1024,
                },
            ],
            images: vec![
                PlannedStackImage {
                    image_ref: "redis:8-alpine".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    manifest_digest: None,
                    config_digest: None,
                    platform: Some("linux/arm64".to_owned()),
                    defaults: Some(OciImageDefaults {
                        env: BTreeMap::from([
                            ("PATH".to_owned(), "/usr/local/bin:/usr/bin:/bin".to_owned()),
                            ("REDIS_DEFAULT".to_owned(), "from-oci".to_owned()),
                        ]),
                        entrypoint: vec!["docker-entrypoint.sh".to_owned()],
                        cmd: vec!["redis-server".to_owned()],
                        working_dir: Some("/data".to_owned()),
                        user: None,
                        stop_signal: Some("SIGINT".to_owned()),
                        exposed_ports: vec!["6379/tcp".to_owned()],
                        labels: BTreeMap::new(),
                    }),
                },
                PlannedStackImage {
                    image_ref: "oven/bun:1.4.4-alpine".to_owned(),
                    erofs_devices: vec!["/dev/vdb".to_owned(), "/dev/vda".to_owned()],
                    manifest_digest: None,
                    config_digest: None,
                    platform: Some("linux/arm64".to_owned()),
                    defaults: None,
                },
            ],
        }
    }

    #[test]
    fn compiles_topologically_ordered_multi_service_manifest() {
        let services = vec![
            DirectVmmServiceSpec {
                id: "web".to_owned(),
                image_ref: "oven/bun:1.4.4-alpine".to_owned(),
                requires_build: false,
                privileged: false,
                argv: vec!["bun".to_owned(), "run".to_owned(), "server.ts".to_owned()],
                entrypoint: None,
                command: None,
                env: vec!["PORT=3000".to_owned()],
                workdir: "/app".to_owned(),
                user: None,
                memory_max_mib: 256,
                depends_on: vec!["redis".to_owned()],
                ports: vec![PortForwardMapping {
                    host_port: 18080,
                    guest_port: 3000,
                }],
                health_http_path: Some(StackHttpProbe::Health("/health".into())),
                health_exec_argv: None,
                health_timing: None,
                wait_for_exit: false,
                stop_signal: None,
                stop_grace_ms: None,
                init: true,
                mounts: vec![ServiceMountSpec {
                    source: "/src".to_owned(),
                    target: "/app".to_owned(),
                    read_only: true,
                }],
                extra_hosts: vec!["app.internal".to_owned()],
            },
            DirectVmmServiceSpec {
                id: "redis".to_owned(),
                image_ref: "redis:8-alpine".to_owned(),
                requires_build: false,
                privileged: false,
                argv: vec!["redis-server".to_owned()],
                entrypoint: None,
                command: None,
                env: Vec::new(),
                workdir: "/".to_owned(),
                user: None,
                memory_max_mib: 128,
                depends_on: Vec::new(),
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: Some(vec!["redis-cli".to_owned(), "ping".to_owned()]),
                health_timing: Some(ServiceHealthTiming {
                    timeout_ms: Some(13_000),
                    interval_ms: Some(1_000),
                    retries: Some(1),
                    start_period_ms: Some(2_000),
                    start_interval_ms: Some(250),
                }),
                wait_for_exit: false,
                stop_signal: Some("SIGINT".to_owned()),
                stop_grace_ms: Some(1_250),
                init: false,
                mounts: Vec::new(),
                extra_hosts: Vec::new(),
            },
        ];
        let manifest = compile_stack_manifest(
            "demo",
            3,
            1024,
            Path::new("/tmp/rootfs"),
            &sample_plan(),
            vec![ShareMountSpec {
                tag: "source".to_owned(),
                host_path: "/tmp/source".to_owned(),
                guest_path: "/src".to_owned(),
                read_only: true,
                hot_reload_root: Some("/tmp".to_owned()),
            }],
            &services,
        )
        .expect("manifest should compile");
        let wire = serde_json::to_vec_pretty(&manifest).unwrap();
        let consumed: hack_vmm::stack_runner::StackManifest =
            serde_json::from_slice(&wire).unwrap();
        consumed.validate(Path::new("/tmp/stack")).unwrap();
        assert_eq!(consumed.name, "demo");
        assert_eq!(consumed.cpus, 3);
        assert_eq!(consumed.rootfs.as_deref(), Some(Path::new("/tmp/rootfs")));
        assert!(consumed.shares[0].readonly);
        assert_eq!(
            consumed.shares[0].hot_reload_root.as_deref(),
            Some(Path::new("/tmp"))
        );
        assert_eq!(consumed.services[0].id, "redis");
        assert_eq!(
            consumed.services[0].health_exec_argv.as_deref(),
            Some(&["redis-cli".to_owned(), "ping".to_owned()][..])
        );
        assert_eq!(
            consumed.services[0].health_timing,
            Some(hack_vmm::stack_runner::StackHealthTiming {
                timeout_ms: Some(13_000),
                interval_ms: Some(1_000),
                retries: Some(1),
                start_period_ms: Some(2_000),
                start_interval_ms: Some(250),
            })
        );
        assert_eq!(consumed.services[0].stop_signal.as_deref(), Some("SIGINT"));
        assert_eq!(consumed.services[0].stop_grace_ms, Some(1_250));
        assert_eq!(consumed.services[1].stop_grace_ms, None);
        assert!(!consumed.services[0].init);
        assert_eq!(consumed.services[0].user, None);
        // Only explicit `extra_hosts` are serialized so manifests without overrides stay legacy-compatible;
        // `hack-vmm` automatically injects sibling service names after negotiating `CAP_CONTAINER_CONFIG`.
        assert!(consumed.services[0].hosts.is_empty());
        assert_eq!(consumed.services[1].id, "web");
        use hack_vmm::stack_runner::StackHttpProbe as RunnerProbe;
        assert_eq!(
            consumed.services[1].health_http_path,
            Some(RunnerProbe::Health("/health".into()))
        );
        let mut routed = services.clone();
        routed[0].health_http_path = Some(StackHttpProbe::Route("/".into()));
        let mut routed_manifest = manifest.clone();
        routed_manifest.services[1].health_http_path = routed[0].health_http_path.clone();
        let routed_wire = serde_json::to_vec(&routed_manifest).unwrap();
        let checked: hack_vmm::stack_runner::StackManifest =
            serde_json::from_slice(&routed_wire).unwrap();
        checked.validate(Path::new("/tmp/stack")).unwrap();
        assert_eq!(
            checked.services[1].health_http_path,
            Some(RunnerProbe::Route("/".into()))
        );
        routed[0].health_http_path = Some(StackHttpProbe::Route("/other".into()));
        assert!(validate_service_health_timing(&routed[0]).is_err());
        assert!(consumed.services[1].init);
        assert_eq!(consumed.services[1].hosts, vec!["app.internal"]);
        assert_eq!(consumed.services[1].mounts.len(), 1);
        assert_eq!(consumed.services[1].mounts[0].source, "/src");
        assert_eq!(consumed.services[1].mounts[0].target, "/app");
        assert!(consumed.services[1].mounts[0].readonly);
        assert_eq!(consumed.disks.len(), 2);

        let mut legacy = serde_json::to_value(&manifest).unwrap();
        let fields = legacy.as_object_mut().unwrap();
        for (wire_name, legacy_name) in [
            ("name", "project_name"),
            ("cpus", "vcpus"),
            ("rootfs", "rootfs_dir"),
        ] {
            let value = fields.remove(wire_name).unwrap();
            fields.insert(legacy_name.to_owned(), value);
        }
        let share = legacy["shares"][0].as_object_mut().unwrap();
        let read_only = share.remove("readonly").unwrap();
        share.insert("read_only".to_owned(), read_only);
        assert_eq!(
            serde_json::from_value::<DirectVmmStackManifest>(legacy).unwrap(),
            manifest
        );
    }

    #[test]
    fn rejects_cyclic_depends_on_and_build_services() {
        let build_svc = vec![DirectVmmServiceSpec {
            id: "api".to_owned(),
            image_ref: "local/api:dev".to_owned(),
            requires_build: true,
            privileged: false,
            argv: vec!["bun".to_owned()],
            entrypoint: None,
            command: None,
            env: Vec::new(),
            workdir: "/".to_owned(),
            user: None,
            memory_max_mib: 256,
            depends_on: Vec::new(),
            ports: Vec::new(),
            health_http_path: None,
            health_exec_argv: None,
            health_timing: None,
            wait_for_exit: false,
            stop_signal: None,
            stop_grace_ms: None,
            init: false,
            mounts: Vec::new(),
            extra_hosts: Vec::new(),
        }];
        assert!(matches!(
            classify_project_eligibility(&build_svc),
            DirectVmmEligibility::FallbackToHackVmmPool { .. }
        ));

        let cycle = vec![
            DirectVmmServiceSpec {
                id: "a".to_owned(),
                image_ref: "redis:8-alpine".to_owned(),
                requires_build: false,
                privileged: false,
                argv: vec!["sh".to_owned()],
                entrypoint: None,
                command: None,
                env: Vec::new(),
                workdir: "/".to_owned(),
                user: None,
                memory_max_mib: 128,
                depends_on: vec!["b".to_owned()],
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: None,
                health_timing: None,
                wait_for_exit: false,
                stop_signal: None,
                stop_grace_ms: None,
                init: false,
                mounts: Vec::new(),
                extra_hosts: Vec::new(),
            },
            DirectVmmServiceSpec {
                id: "b".to_owned(),
                image_ref: "redis:8-alpine".to_owned(),
                requires_build: false,
                privileged: false,
                argv: vec!["sh".to_owned()],
                entrypoint: None,
                command: None,
                env: Vec::new(),
                workdir: "/".to_owned(),
                user: None,
                memory_max_mib: 128,
                depends_on: vec!["a".to_owned()],
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: None,
                health_timing: None,
                wait_for_exit: false,
                stop_signal: None,
                stop_grace_ms: None,
                init: false,
                mounts: Vec::new(),
                extra_hosts: Vec::new(),
            },
        ];
        let err = compile_stack_manifest(
            "cycle",
            2,
            1024,
            Path::new("/tmp/rootfs"),
            &sample_plan(),
            Vec::new(),
            &cycle,
        )
        .expect_err("cycle must fail");
        assert_eq!(err.code, "direct_vmm_dependency_cycle");
    }

    #[test]
    fn merges_oci_defaults_and_supports_agent_only_manifest() {
        let services = vec![DirectVmmServiceSpec {
            id: "cache".to_owned(),
            image_ref: "redis:8-alpine".to_owned(),
            requires_build: false,
            privileged: false,
            argv: Vec::new(),
            entrypoint: None,
            command: Some(vec![
                "redis-server".to_owned(),
                "--appendonly".to_owned(),
                "yes".to_owned(),
            ]),
            env: vec![
                "REDIS_DEFAULT=from-compose".to_owned(),
                "EXTRA=1".to_owned(),
            ],
            workdir: String::new(),
            user: Some("999:999".to_owned()),
            memory_max_mib: 256,
            depends_on: Vec::new(),
            ports: Vec::new(),
            health_http_path: None,
            health_exec_argv: Some(vec!["redis-cli".to_owned(), "ping".to_owned()]),
            health_timing: None,
            wait_for_exit: false,
            stop_signal: None,
            stop_grace_ms: None,
            init: false,
            mounts: Vec::new(),
            extra_hosts: Vec::new(),
        }];

        let manifest = compile_stack_manifest_with_agent(
            "agent-only-demo",
            2,
            512,
            Path::new("/abs/hack-vm-agent"),
            &sample_plan(),
            Vec::new(),
            &services,
        )
        .expect("agent-only manifest with OCI defaults should compile");

        assert!(manifest.rootfs_dir.is_none());
        assert_eq!(manifest.agent.as_deref(), Some("/abs/hack-vm-agent"));
        assert_eq!(
            manifest.services[0].argv,
            vec![
                "docker-entrypoint.sh",
                "redis-server",
                "--appendonly",
                "yes"
            ]
        );
        assert_eq!(manifest.services[0].workdir, "/data");
        assert_eq!(manifest.services[0].stop_signal.as_deref(), Some("SIGINT"));
        assert_eq!(manifest.services[0].user.as_deref(), Some("999:999"));
        assert!(manifest.services[0].hosts.is_empty());
        assert!(
            manifest.services[0]
                .env
                .contains(&"REDIS_DEFAULT=from-compose".to_owned())
        );
        assert!(manifest.services[0].env.contains(&"EXTRA=1".to_owned()));
        assert!(
            manifest.services[0]
                .env
                .contains(&"PATH=/usr/local/bin:/usr/bin:/bin".to_owned())
        );

        let wire = serde_json::to_vec_pretty(&manifest).unwrap();
        let raw_json: serde_json::Value = serde_json::from_slice(&wire).unwrap();
        assert!(
            raw_json.get("rootfs").is_none(),
            "agent-only manifest must omit rootfs when None"
        );
        assert_eq!(raw_json["agent"], "/abs/hack-vm-agent");
        let consumed: hack_vmm::stack_runner::StackManifest =
            serde_json::from_slice(&wire).unwrap();
        consumed.validate(Path::new("/tmp/stack")).unwrap();
        assert!(consumed.rootfs.is_none());
        assert_eq!(
            consumed.agent.as_deref(),
            Some(Path::new("/abs/hack-vm-agent"))
        );

        // Overriding entrypoint clears OCI default Cmd per Docker/OCI rules.
        let mut entry_override = services;
        entry_override[0].entrypoint = Some(vec!["/bin/custom".to_owned()]);
        entry_override[0].command = None;
        let m2 = compile_stack_manifest(
            "entry-override",
            2,
            512,
            Path::new(""),
            &sample_plan(),
            Vec::new(),
            &entry_override,
        )
        .unwrap()
        .with_agent_only(Path::new("/abs/hack-vm-agent"));
        assert!(m2.rootfs_dir.is_none());
        assert_eq!(m2.services[0].argv, vec!["/bin/custom"]);

        // Explicit root user and Linux u32::MAX (-1) sentinel requests must be rejected as ineligible.
        for bad_user in [
            "0",
            "0:0",
            "4294967295",
            "4294967295:70",
            "70:4294967295",
            "root",
            "root:root",
            "1000:0",
            "postgres:root",
        ] {
            let mut root_svc = entry_override.clone();
            root_svc[0].user = Some(bad_user.to_owned());
            assert!(
                matches!(
                    classify_project_eligibility_with_plan(&root_svc, &sample_plan()),
                    DirectVmmEligibility::FallbackToHackVmmPool { .. }
                ),
                "expected user '{bad_user}' to be ineligible"
            );
        }

        // OCI image default `User: "root"` maps to `None` (hardened unprivileged default), while
        // non-root OCI image default `User: "postgres"` is inherited when Compose omits `user`.
        let mut plan_with_users = sample_plan();
        plan_with_users.images[0].defaults.as_mut().unwrap().user = Some("root".to_owned());
        let mut no_compose_user = entry_override.clone();
        no_compose_user[0].user = None;
        let m_root_oci = compile_stack_manifest_with_agent(
            "root-oci-user",
            2,
            512,
            Path::new("/abs/hack-vm-agent"),
            &plan_with_users,
            Vec::new(),
            &no_compose_user,
        )
        .unwrap();
        assert_eq!(m_root_oci.services[0].user, None);

        plan_with_users.images[0].defaults.as_mut().unwrap().user = Some("postgres".to_owned());
        let m_nonroot_oci = compile_stack_manifest_with_agent(
            "nonroot-oci-user",
            2,
            512,
            Path::new("/abs/hack-vm-agent"),
            &plan_with_users,
            Vec::new(),
            &no_compose_user,
        )
        .unwrap();
        assert_eq!(m_nonroot_oci.services[0].user.as_deref(), Some("postgres"));

        // `/etc` bind mounts without explicit `extra_hosts` remain eligible and compile cleanly
        // so legacy agents lacking `CAP_CONTAINER_CONFIG` stay compatible; explicit `extra_hosts`
        // conflicting with `/etc` or `/etc/hosts` bind mounts are rejected immediately.
        let mut etc_legacy = entry_override.clone();
        etc_legacy[0].user = None;
        etc_legacy[0].extra_hosts.clear();
        etc_legacy[0].mounts.push(ServiceMountSpec {
            source: "/mnt/etc".to_owned(),
            target: "/etc".to_owned(),
            read_only: true,
        });
        assert_eq!(
            classify_project_eligibility_with_plan(&etc_legacy, &sample_plan()),
            DirectVmmEligibility::Eligible
        );
        let compiled_etc_legacy = compile_stack_manifest_with_agent(
            "etc-legacy",
            2,
            512,
            Path::new("/abs/hack-vm-agent"),
            &sample_plan(),
            Vec::new(),
            &etc_legacy,
        )
        .expect("/etc bind mount without explicit extra_hosts must compile");
        assert!(compiled_etc_legacy.services[0].hosts.is_empty());

        let mut etc_explicit = etc_legacy;
        etc_explicit[0].extra_hosts = vec!["db.internal".to_owned()];
        assert!(matches!(
            classify_project_eligibility_with_plan(&etc_explicit, &sample_plan()),
            DirectVmmEligibility::FallbackToHackVmmPool { .. }
        ));
        assert!(
            compile_stack_manifest_with_agent(
                "etc-explicit",
                2,
                512,
                Path::new("/abs/hack-vm-agent"),
                &sample_plan(),
                Vec::new(),
                &etc_explicit,
            )
            .is_err(),
            "/etc bind mount with explicit extra_hosts must be rejected"
        );

        // Invalid or unsupported health_timing settings must fail eligibility and compilation.
        for bad_timing in [
            ServiceHealthTiming {
                timeout_ms: Some(10),
                ..Default::default()
            },
            ServiceHealthTiming {
                interval_ms: Some(0),
                ..Default::default()
            },
            ServiceHealthTiming {
                retries: Some(0),
                ..Default::default()
            },
            ServiceHealthTiming {
                start_period_ms: Some(600_001),
                ..Default::default()
            },
            ServiceHealthTiming {
                start_interval_ms: Some(200),
                ..Default::default()
            },
        ] {
            let mut bad_svc = entry_override.clone();
            bad_svc[0].user = None;
            bad_svc[0].health_timing = Some(bad_timing);
            assert!(matches!(
                classify_project_eligibility_with_plan(&bad_svc, &sample_plan()),
                DirectVmmEligibility::FallbackToHackVmmPool { .. }
            ));
            assert!(
                compile_stack_manifest_with_agent(
                    "bad-health-timing",
                    2,
                    512,
                    Path::new("/abs/hack-vm-agent"),
                    &sample_plan(),
                    Vec::new(),
                    &bad_svc,
                )
                .is_err()
            );
        }
        // Orphan health_timing without a health probe must also be rejected.
        let mut orphan_timing = entry_override;
        orphan_timing[0].user = None;
        orphan_timing[0].health_exec_argv = None;
        orphan_timing[0].health_http_path = None;
        orphan_timing[0].health_timing = Some(ServiceHealthTiming {
            timeout_ms: Some(13_000),
            interval_ms: Some(1_000),
            retries: Some(1),
            ..Default::default()
        });
        assert!(matches!(
            classify_project_eligibility_with_plan(&orphan_timing, &sample_plan()),
            DirectVmmEligibility::FallbackToHackVmmPool { .. }
        ));
        assert!(
            compile_stack_manifest_with_agent(
                "orphan-health-timing",
                2,
                512,
                Path::new("/abs/hack-vm-agent"),
                &sample_plan(),
                Vec::new(),
                &orphan_timing,
            )
            .is_err()
        );
    }
}
