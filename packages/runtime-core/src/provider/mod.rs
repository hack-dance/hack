//! Experimental WU02 provider boundary; live qualification is reported separately.
pub mod admission;
mod agent;
mod agent_v2;
mod artifact;
mod boot_budget;
pub mod direct_project;
pub mod direct_vmm;
mod pool_layout;
use pool_layout::PoolLayout;
mod boot_history;
mod bridge;
pub mod build_policy;
pub mod build_scan;
pub mod claim;
mod config_audit;
mod dependency_socket;
mod go_json;
pub use bridge::BridgeIntent;
pub use dependency_socket::quiescent_recovery as quiescent_dependency_socket_recovery;
pub use dependency_socket::recovery as dependency_socket_recovery;
pub use dependency_socket::{
    DependencySocketIntent, DependencySocketObservation, DependencySocketPath,
    dependency_socket_paths,
};
mod disk_audit;
mod disk_template;
mod engine;
pub mod environment;
#[cfg(test)]
mod environment_probe_test;
pub mod environment_recovery;
pub mod graph;
#[cfg(target_os = "macos")]
mod host_pin;
pub mod hot_reload;
pub mod temp_aliases;
pub use engine::{EngineInfo, info as engine_info};
#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod gateway_probe_test;
pub mod guest_storage;
#[cfg(any(target_os = "macos", feature = "native-config-plan"))]
mod guest_tool;
pub mod host_endpoint;
pub mod hostname_authority;
pub mod http_probe;
pub mod https_recovery;
mod identity;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use identity::daemon::DaemonProcess;
pub mod image_build;
pub mod image_ensure;
mod image_load;
pub mod image_platform;
pub mod image_policy;
pub mod image_reference;
mod image_tag_store;
pub mod interactive_evidence;
#[cfg(any(all(target_os = "macos", feature = "native-config-plan"), test))]
mod interactive_handoff;
#[cfg(any(target_os = "macos", test))]
pub mod interactive_session;
#[cfg(any(target_os = "macos", test))]
pub mod interactive_terminal;
pub mod managed_environment;
#[cfg(feature = "native-config-plan")]
mod native_environment;
#[cfg(feature = "native-config-plan")]
pub mod native_input;
mod network_retry;
pub mod private_deadline;
pub mod private_input;
mod registry_credentials;
pub mod registry_image;
pub mod relay_auth;
pub mod relay_client;
pub mod relay_frame;
pub mod relay_integrity;
#[cfg(target_os = "macos")]
pub mod relay_loop;
#[cfg(target_os = "macos")]
pub mod relay_owner;
pub mod resources;
pub mod shared_https;
#[cfg(target_os = "macos")]
pub mod shared_https_recovery;
#[cfg(any(
    test,
    feature = "native-config-plan",
    feature = "storage-root-witness-tool"
))]
// Host clients and the guest executable use different parts of this shared codec.
#[allow(dead_code)]
mod storage_root_witness;
#[cfg(feature = "storage-root-witness-tool")]
#[doc(hidden)]
pub fn storage_root_witness_tool() -> std::process::ExitCode {
    storage_root_witness::entry()
}
pub mod storage_usage;
#[cfg(all(test, unix))]
mod test_executable;
#[cfg(all(test, unix))]
pub(crate) use test_executable::{ISOLATED_HANG_GUARD, run_isolated};
#[cfg(all(test, unix))]
mod test_socket;
pub use image_load::{load as load_image, load_with as load_image_with};
mod lifecycle;
pub use lifecycle::{
    StartHold, cancel_memory_return_for_start, host_filesystem, run_disk_trim_worker,
    run_memory_return_worker,
};
mod network_intent;
mod network_update;
pub use network_update::{enable_internet, extend_network};
mod project_share;
pub use project_share::{MAX_PROJECT_SHARES, ProjectShareIntent};
mod share_update;
pub use share_update::{
    add_project_share, add_project_share_stopping_idle_pool, remove_project_share,
};
mod network_tools;
pub mod prepared_base;
mod prepared_inventory;
pub mod prepared_start;
pub mod prepared_store;

/// Prepare the pinned guest networking inputs without starting a runtime.
pub fn prepare_network_tools(
    candidate: &Candidate,
    directory: &Path,
) -> Result<impl Serialize, CandidateError> {
    network_tools::prepare(candidate, directory)
}

pub use network_intent::NetworkIntent;
mod process;
mod profile;
mod provider_line;
pub use profile::Profile;
pub mod publication;
mod publication_stage;
pub mod publisher;
#[cfg(test)]
mod source_failure_test;
mod source_job;
#[cfg(test)]
mod source_job_test;
#[cfg(test)]
mod source_output_test;
mod source_probe;
mod source_sync;
mod source_transfer;
#[cfg(test)]
mod source_watch_test;
#[cfg(test)]
mod supervisor_loss_test;
pub use source_job::{SourceJob, SourceJobEvent, reconcile_source_job, run_source_job};
pub use source_probe::{ProbeReceipt, verify as verify_source};
pub use source_sync::{SyncReceipt, SyncSession, sync_status};
pub mod setup;
mod socket_requests;
pub(crate) mod state;
mod tree_witness;
pub use lifecycle::{
    AfterForcedStop, InterruptedOwners, LiveRuns, PreparedBaseBuilt, RuntimeStatus, WarmUpOutcome,
    after_forced_stop, build_prepared_base, check_project_share, check_project_share_with_bridges,
    down, prepared_base_status, probe_with_profile, recover, remove_prepared_base,
    repair_provider_trees, run_project, status, up, up_warm, up_with_bridge, up_with_capabilities,
    up_with_minimum_bridges, up_with_network_sockets, up_with_prepared_base, up_with_profile,
    up_with_project_share, up_with_retained_project_share, up_with_socket_requests,
    up_with_sockets, upgrade_provider_tree, verify_prepared_base,
};
pub use socket_requests::SocketRequests;
pub use source_transfer::{
    TransferReceipt, publish as publish_source, reconcile as reconcile_source_publication,
};
pub mod vm_backend;
pub use vm_backend::{
    HackVmmBackend, SelectedVmBackend, VmBackend, VmBackendIdentity, VmBackendKind, VmCommandSpec,
    VmHealthStatus, VmLaunchRequest, VmLifecycleState, VmPreflightReport, VmStopRequest,
};

use crate::{Candidate, CandidateError};
use serde::Serialize;
use std::path::Path;

#[derive(Serialize)]
pub struct Status {
    pub checkpoint: &'static str,
    pub lifecycle_qualified: bool,
    pub artifact_prepared: bool,
    pub engine_prepared: bool,
    /// The pinned BuildKit client, which only image builds need. `false` for a home
    /// that never prepared it; a prepared client is verified, and one that changed is
    /// an error.
    pub builder_prepared: bool,
    pub memory_admission: admission::Admission,
    pub runtime_effects: [&'static str; 0],
}

pub fn probe(candidate: &Candidate) -> Result<Status, CandidateError> {
    let engine_prepared = candidate
        .state_root
        .join("providers/docker.json")
        .try_exists()
        .map_err(state::io)?;
    if engine_prepared {
        artifact::verify_engine(candidate)?;
    }
    let prepared = vm_backend::HackVmmBackend::resolve(candidate)
        .and_then(|backend| backend.preflight())
        .map(|report| report.ready)
        .unwrap_or(false);
    let builder_prepared = artifact::builder_prepared(candidate)?;
    Ok(Status {
        checkpoint: "WU02-provider-preflight",
        lifecycle_qualified: false,
        artifact_prepared: prepared,
        engine_prepared,
        builder_prepared,
        memory_admission: admission::probe(&candidate.checkout)?,
        runtime_effects: [],
    })
}

pub fn prepare_engine(
    candidate: &Candidate,
    archive: &Path,
) -> Result<impl Serialize, CandidateError> {
    artifact::prepare_engine(candidate, archive)
}

/// Prepare the pinned host BuildKit client from its exact release asset.
pub fn prepare_builder(
    candidate: &Candidate,
    binary: &Path,
) -> Result<impl Serialize, CandidateError> {
    artifact::prepare_builder(candidate, binary)
}

#[cfg(test)]
mod graph_probe_test;
