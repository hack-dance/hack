//! VM effects, private to the lifecycle owner that admits and records each attempt.
pub(super) mod hack_vmm_cli;

use super::admission_pool::{FreshCreate, StartPermit};
use super::boot_agent::BootAgent;
use crate::provider::{NetworkIntent, ProjectShareIntent};
use crate::{Candidate, CandidateError};
use std::path::PathBuf;

/// Directory holding the pool's runtime owner, locks, sockets, and `hack-vmm` state.
/// Kept at `run/smolvm` on disk so existing homes upgraded from `next.36` stay readable.
pub(in crate::provider::lifecycle) fn root(candidate: &Candidate) -> PathBuf {
    candidate.state_root.join("run/smolvm")
}

/// Creation inputs shared by ordinary pools and disposable prepared-base verifiers.
/// The backend is bound to one machine identity. A successful create acknowledges its
/// definition only; the lifecycle owner still proves disks and process identity after boot.
pub(super) struct MachineSpec {
    pub cpus: u32,
    pub memory_mib: u32,
    pub storage_gib: u32,
    pub overlay_gib: u32,
    pub engine_share: Option<PathBuf>,
    pub amd64_translation: bool,
    pub project_shares: Vec<ProjectShareIntent>,
    pub network: NetworkIntent,
    pub exposed_sockets: Vec<String>,
    pub mounted_sockets: Vec<(PathBuf, String)>,
}

/// Synchronous effects on one machine. Callers retain admission, leases, durable intent,
/// identity checks and recovery decisions. Acknowledgments never prove a process present
/// or absent. Errors preserve the existing codes and diagnostics, including uncertainty.
/// In particular, a failed start must be inspected before another start is admitted.
/// Create/start consume unforgeable admission tokens at this boundary, including
/// the separately admitted disposable verifier; constructing an adapter grants neither.
pub(super) trait VmBackend {
    fn create(&self, spec: &MachineSpec, fresh: FreshCreate) -> Result<(), CandidateError>;
    fn start(&self, permit: StartPermit, agent: BootAgent) -> Result<(), CandidateError>;
    /// Ask the backend to stop. The caller must still observe the retained process exit.
    fn stop(&self) -> Result<(), CandidateError>;
    /// Caller must establish the existing recovery/teardown authority before deletion.
    fn delete_forced(&self) -> Result<(), CandidateError>;
    fn enable_translation(&self) -> Result<(), CandidateError>;
}
