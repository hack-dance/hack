//! Fresh owned graph attempts. Recovery only observes or cleans recorded resources; never replay.
pub mod interactive_exec;
pub mod one_off;
#[cfg(any(target_os = "macos", test))]
pub mod status;
use super::engine::inspection::Inspection;
mod service_exec;
pub use service_exec::{
    PinnedServiceExecOptions, ServiceExecOptions, ServiceExecResult, service_exec,
    service_exec_generation, service_exec_pinned, service_exec_pinned_checked,
    service_exec_pinned_with_environment, service_exec_pinned_with_environment_checked,
    service_exec_with_environment,
};
mod sleep;
use sleep::{SLEEP_INTENT, SLEEPING, WAKE_INTENT};
pub use sleep::{sleep, wake, wake_with_expected};
#[cfg(any(test, target_os = "macos"))]
mod extend;
mod hostname_change;
mod normalized;
mod plan_reconcile;
#[cfg(any(test, target_os = "macos"))]
mod restart_in_place;
#[cfg(target_os = "macos")]
pub use normalized::run_normalized_with_host_dependencies_until;
pub use normalized::{
    NormalizedInputIdentity, NormalizedRunOptions, compile_normalized_inputs, run_normalized,
};
#[cfg(target_os = "macos")]
mod absent_publication_cleanup;
mod admission;
#[cfg(any(target_os = "macos", test))]
mod boot_match;
mod cache_provenance;
mod cache_retention;
mod dependency_hosts;
#[cfg(target_os = "macos")]
mod dependency_slots;
#[cfg(target_os = "macos")]
mod host_pin_recovery;
#[cfg(target_os = "macos")]
mod interrupted_start_cleanup;
#[cfg(target_os = "macos")]
pub(crate) mod publication_gate;
#[cfg(target_os = "macos")]
pub(crate) mod quiescent_dependency_recovery;
#[cfg(target_os = "macos")]
pub use absent_publication_cleanup::{
    inspect as inspect_absent_publication_cleanup, recover as recover_absent_publication_cleanup,
};
#[cfg(target_os = "macos")]
mod source_device_rebind;
#[cfg(target_os = "macos")]
pub use dependency_slots::{
    inspect as dependency_reservations, recover_orphan as recover_dependency_reservation,
};
#[cfg(target_os = "macos")]
pub use host_pin_recovery::{inspect as inspect_host_pin_recovery, recover as recover_host_pins};
#[cfg(target_os = "macos")]
pub use interrupted_start_cleanup::{
    inspect as inspect_interrupted_start_cleanup, recover as recover_interrupted_start_cleanup,
};
#[cfg(all(test, target_os = "macos"))]
pub(in crate::provider) use source_device_rebind::fixture_https_witness;
#[cfg(target_os = "macos")]
pub(in crate::provider) use source_device_rebind::https_devices;
#[cfg(target_os = "macos")]
pub use source_device_rebind::{
    inspect as inspect_source_device_rebind, recover as recover_source_device_rebind,
};
mod cache_quarantine;
mod initializer_cache;
pub use cache_quarantine::{
    CacheQuarantineTarget, inspect_cache_quarantine, quarantine_cache, resolve_cache_quarantine,
};
mod volume_identity;
mod volume_subpaths;
pub use dependency_hosts::dependency_address;
#[cfg(target_os = "macos")]
pub mod foreground;
#[cfg(any(target_os = "macos", test))]
mod owner_loop;
mod startup;
pub(crate) use config::{compose_start_readiness, compose_start_refusals};
mod startup_failure;
#[cfg(any(target_os = "macos", test))]
mod startup_logs;
#[cfg(target_os = "macos")]
pub use startup::{Dependency, HostRelayRuntime, RefreshPolicy};
mod archive;
pub use archive::archive;
mod bridge_recovery;
mod bridges;
pub use bridge_recovery::{export_bridge_recovery, inspect_bridge_recovery};
pub use bridges::BridgeDemand;
pub(in crate::provider) use bridges::{
    initialize_owner_registry, require_free_slots, verify_owner_registry,
};
#[cfg(target_os = "macos")]
mod acknowledged_publisher;
mod cleanup_diagnostics;
mod cleanup_enrollment;
#[cfg(target_os = "macos")]
pub use acknowledged_publisher::{
    AcknowledgedPublisherSelection, inspect_missing_publication_lock,
    release_dependencies as release_acknowledged_dependencies,
    retire as retire_acknowledged_publisher, retire_missing_publication_lock,
};
#[cfg(target_os = "macos")]
mod dead_owner_cleanup;
#[cfg(target_os = "macos")]
mod legacy_cleanup_enrollment;
#[cfg(target_os = "macos")]
mod live_owner_cleanup;
#[cfg(target_os = "macos")]
pub(in crate::provider) use dead_owner_cleanup::HttpsArchiveGuard;
#[cfg(target_os = "macos")]
pub use dead_owner_cleanup::recover_cleanup;
#[cfg(target_os = "macos")]
pub use dead_owner_cleanup::retire_recovered_publisher;
#[cfg(target_os = "macos")]
pub use live_owner_cleanup::recover_live_owner;
#[cfg(target_os = "macos")]
mod unadmitted_owner;
#[cfg(target_os = "macos")]
pub use unadmitted_owner::retire_unadmitted_owner;

mod config;
mod dependency_cache;
mod image_environment;
mod image_process;
mod image_user;
mod image_volumes;
#[cfg(feature = "native-config-plan")]
pub mod native;
pub use cleanup_enrollment::{Phase as RelayCleanupPhase, RelayCleanup};
mod endpoints;
#[cfg(target_os = "macos")]
mod host_relay;
#[cfg(target_os = "macos")]
pub use host_relay::{
    HostRelayService, cleanup_with_relay, confirm_relay_cleanup, resume_relay_cleanup,
};
mod relay;
mod restart_policy;
pub use bridges::{
    ReserveBridgeOptions, RouteSlot, inspect_bridges, publish_bridge, reconcile_bridges,
    release_bridge, reserve_bridge, start_bridge,
};
mod environment;
pub use endpoints::GuestEndpoint;
#[cfg(all(test, feature = "environment-launcher"))]
mod environment_crash_test;
mod launcher;
mod probes;
mod process_refusals;
mod spec;
#[cfg(all(test, feature = "environment-launcher"))]
mod startup_test;
pub use environment::stage_environment;
mod export;
pub use export::{Export, export};
#[cfg(any(target_os = "macos", all(target_os = "linux", test)))]
mod host_root_retirement;
mod journal;
mod retention;
#[cfg(target_os = "macos")]
pub use host_root_retirement::retire_pruned;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod retired_history;
mod storage;
mod storage_inventory;
pub use retention::{prune, reconcile_export};
pub use storage_inventory::inventory as storage_inventory;
mod restore;
#[cfg(target_os = "macos")]
pub(in crate::provider) mod retained_startup;
#[cfg(target_os = "macos")]
pub use retained_startup::preflight as retained_startup_preflight;
mod log_follow;
mod restore_history;
mod routes;
mod service_logs;
pub use log_follow::{LogFollowOptions, LogFragment, follow_logs, follow_native_logs};
mod shutdown;
pub use service_logs::{
    ServiceLogOptions, ServiceLogResult, ServiceSelection, current_service_logs, service_logs,
    service_selection,
};
pub use shutdown::{
    inspect_rebase as inspect_shutdown_rebase, recover_rebase as recover_shutdown_rebase,
};
mod source;
pub use super::environment::{ManagedFile, ManagedFiles, ManagedInput};
use super::{engine::Engine, state};
use crate::{
    Candidate, CandidateError,
    project::{
        self, PlanOptions,
        execution::{self, Condition, Driver, Event, Health, Observation},
    },
};
use reqwest::Method;
pub use restore::{restore, restore_with_environment};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
pub use source::SourceBinding;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    time::Duration,
};

const MAX_SERVICES: usize = super::environment::MAX_MANAGED_SERVICES;
const MAX_NETWORKS: usize = 32;
const MAX_MEMORY_BYTES: u64 = 4 * 1024 * 1024 * 1024;
// Keep guest kernel/engine headroom outside all graph reservations. This only
// applies to the development profile; research comparison budgets are unchanged.
const GUEST_MEMORY_RESERVE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_TOTAL_MEMORY_BYTES: u64 =
    super::Profile::Development.memory_mib() as u64 * 1024 * 1024 - GUEST_MEMORY_RESERVE_BYTES;
const MAX_VOLUMES: usize = 16;

fn error(code: &'static str, message: impl Into<crate::ErrorMessage>) -> CandidateError {
    CandidateError::new(code, message)
}
fn not_retained() -> CandidateError {
    error(
        "graph_cleanup_not_retained",
        "Stopped-only data removal refused: the graph is not stopped with retained data. Nothing was stopped or removed.",
    )
}
fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn image_id(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|s| hex(s, 64))
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Container,
    Network,
    Volume,
}
impl Kind {
    fn word(self) -> &'static str {
        match self {
            Self::Container => "container",
            Self::Network => "network",
            Self::Volume => "volume",
        }
    }
    fn collection(self) -> &'static str {
        match self {
            Self::Container => "containers",
            Self::Network => "networks",
            Self::Volume => "volumes",
        }
    }
}
/// One reviewed Compose `127.0.0.1:host_port:target/tcp` publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoopbackPort {
    pub host_port: u16,
    pub target: u16,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resource {
    /// Explicitly enrolled local HTTPS intent, not a claim of active publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<project::RoutingPlan>,
    /// Admitted Compose `ports` published on host IPv4 loopback by the
    /// foreground owner. Intent only; publication is a separate owned effect.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loopback_ports: Vec<LoopbackPort>,
    /// Ordered logical attachments; absent only on legacy container receipts or non-containers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub networks: Option<Vec<String>>,
    /// Legacy graphs are internal; outbound requires an explicitly admitted pool.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outbound: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<dependency_cache::CacheBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_provenance: Option<cache_provenance::CacheProvenance>,
    /// Admitted `x-hack-disposable-cache` directories of an ordinary owned volume.
    /// Fixed at admission; only these exact paths may be explicitly quarantined.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disposable_caches: Vec<String>,
    /// Admitted engine restart policy of a container; absent means `no`.
    /// Only this receipt field authorizes engine restart states during stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_policy: Option<restart_policy::RestartPolicy>,
    pub kind: Kind,
    pub key: String,
    pub name: String,
    pub id: Option<String>,
    /// Cleanup verified and recorded the ID from an unacknowledged create.
    /// Cleanup authorizations selected before that observation bound a missing ID.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cleanup_observed_create: bool,
    pub image: Option<String>,
    pub phase: String,
    /// The service's reviewed opt-in policy for running a `linux/amd64` image under Rosetta
    /// translation. Admission still requires an amd64 image to come from a
    /// translation-enabled pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amd64_emulation: Option<crate::project::Amd64Emulation>,
}

impl Resource {
    fn has_unacknowledged_create(&self) -> bool {
        // The execution driver records "uncertain" if the engine create call
        // fails before returning the ID, including when its reply is lost.
        self.kind == Kind::Container
            && self.id.is_none()
            && matches!(self.phase.as_str(), "create-intent" | "uncertain")
    }

    fn has_cleanup_observed_id(&self, graph_phase: &str) -> bool {
        self.cleanup_observed_create
            && self.kind == Kind::Container
            && self.id.as_deref().is_some_and(|id| hex(id, 64))
            && matches!(
                (graph_phase, self.phase.as_str()),
                (
                    "cleanup-intent" | "reconciled-cleanup-only",
                    "create-intent" | "uncertain" | "absent"
                ) | ("stopped-data-retained" | "removed", "absent")
            )
    }

    /// Cleanup may resolve a missing create ID once. It still must match a
    /// known ID when checking a receipt-bound authorization or archive.
    #[cfg(any(target_os = "macos", test))]
    fn matches_cleanup_id(&self, current: &Self, graph_phase: &str) -> bool {
        self.id == current.id
            || (self.has_unacknowledged_create() && current.has_cleanup_observed_id(graph_phase))
    }
}

/// The phases of a start in progress, before every service has started: fresh,
/// restore and restart.
pub(super) const START_PHASES: [&str; 3] = ["preparing", "restoring", "restarting"];
/// A start in progress whose services have all started (Compose's "started"); the
/// start it belongs to is in [`Receipt::started_from`]. `Ready` moves it on to
/// `ready-observed`, a failure to `failed-retained`.
pub(super) const STARTED_OBSERVED: &str = "started-observed";

impl Receipt {
    /// Set the receipt's phase. `started_from` belongs to `started-observed` only, so
    /// every phase change clears it; [`mark_started`] is its only writer.
    pub(super) fn set_phase(&mut self, phase: &str) {
        self.phase = phase.into();
        self.started_from = None;
        if phase != "ready-observed" {
            self.extending.clear();
        }
    }
}

/// A failure in `started-observed` is a failure after `up` returned only when the
/// owner says `up` returned there (`--returned-at-started`); otherwise (`up --wait`
/// still waiting) it stays an ordinary startup failure and nothing is recorded.
fn record_failure_after_started(
    startup: Option<&(dyn startup::Driver + '_)>,
    root: &std::path::Path,
    receipt: &Receipt,
    failure: &CandidateError,
    below_goal: &[String],
) {
    if startup.is_some_and(|startup| startup.returned_at_started()) {
        startup_failure::record_after_started(root, receipt, failure, below_goal);
    }
}

/// `Session::record(AllStarted)`. Only a start whose driver reports it (`--report-
/// started`) records the phase; any other start leaves the receipt untouched and saves
/// nothing. Otherwise the phase is saved first, then the driver is told. A failed save
/// fails the start; its caller then retains the attempt as `failed-retained`.
fn record_all_started(
    receipt: &mut Receipt,
    root: &std::path::Path,
    startup: Option<&mut (dyn startup::Driver + '_)>,
) -> Result<(), CandidateError> {
    let Some(startup) = startup.filter(|startup| startup.reports_started()) else {
        return Ok(());
    };
    mark_started(receipt)?;
    state::write(&root.join("state.json"), receipt)?;
    let run = receipt.run.clone();
    startup.all_started(&run)
}

/// Move a start in progress (`preparing`, `restoring` or `restarting`) to
/// `started-observed`, remembering which start it is. Any other phase refuses.
pub(super) fn mark_started(receipt: &mut Receipt) -> Result<(), CandidateError> {
    if !START_PHASES.contains(&receipt.phase.as_str()) {
        return Err(error(
            "graph_replay_refused",
            "Only a start in progress can observe every service started.",
        ));
    }
    let from = std::mem::replace(&mut receipt.phase, STARTED_OBSERVED.into());
    receipt.started_from = Some(from);
    Ok(())
}

/// The start phase a receipt is in, seeing through `started-observed` to the start
/// it belongs to, so checks of a start in progress keep their meaning.
pub(super) fn start_phase(receipt: &Receipt) -> &str {
    match (receipt.phase.as_str(), receipt.started_from.as_deref()) {
        (STARTED_OBSERVED, Some(from)) => from,
        (phase, _) => phase,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    /// With phase `started-observed`: the start phase it came from (`preparing`,
    /// `restoring` or `restarting`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_from: Option<String>,
    /// Newly enrolled services whose targeted start has not committed. The
    /// original graph stays ready and retains ownership of both sets.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub extending: BTreeSet<String>,
    /// Container IDs whose `POST /containers/{id}/pause` wave was durably
    /// armed in `sleep-intent` and has not yet been proven settled. While
    /// non-empty, same-boot `sleep` and `wake` refuse to treat
    /// `State.Paused == false` as proof that no pause is still in flight;
    /// cleanup settles crash-ambiguous entries by stopping and removing the
    /// container IDs and proving absence before committing `stopped-data-retained`
    /// or `removed`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub sleep_pending: BTreeSet<String>,
    /// Container IDs whose `POST /containers/{id}/unpause` wave was durably
    /// armed in `wake-intent` and has not yet been proven settled. While
    /// non-empty, same-boot `wake` and `sleep` refuse to resend unpause or
    /// start an opposite pause until inspection proves the in-flight unpause
    /// settled (absent, `State.Paused == false`, or stopped); cleanup commits
    /// `cleanup-intent` before overriding any still-paused entry and clears it
    /// once container absence is proven.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub wake_pending: BTreeSet<String>,
    /// Most recent observed startup failure; retained after cleanup and replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_failure: Option<startup_failure::Failure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized_input: Option<NormalizedInputIdentity>,
    /// Logical review of the combined input. Resource labels retain the plan
    /// under which the run enrolled, so cleanup and mapping can use one fence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_plan_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_startup: Option<startup::Startup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_cleanup: Option<RelayCleanup>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub probes: BTreeMap<String, probes::Probe>,
    pub version: u32,
    pub run: String,
    pub owner: String,
    pub namespace: String,
    pub plan_id: String,
    pub phase: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub environment_attached: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub initializer_cache_release: BTreeMap<String, initializer_cache::Record>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceBinding>,
    pub readiness: BTreeMap<String, Condition>,
    pub resources: BTreeMap<String, Resource>,
}
#[derive(Serialize)]
pub struct Snapshot {
    pub receipt: Receipt,
    pub journal_incomplete: bool,
    /// Presentation only; native recovery selection still validates all evidence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_cleanup: Option<cleanup_diagnostics::PendingCleanup>,
    /// A start that failed after `started-observed`, read from its own run-directory
    /// file; see [`startup_failure::AfterStarted`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_after_started: Option<startup_failure::AfterStarted>,
    #[cfg(target_os = "macos")]
    pub interrupted_start_cleanup_incomplete: bool,
    /// A lost-removal repair (HACK-2719) removed containers again but its storage
    /// barrier has not confirmed: the stop is not yet durable, whatever the guest
    /// lists now. Only that repair, run again, clears it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lost_removal_pending: bool,
    pub observations: BTreeMap<String, Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub startup_observed_ports: Vec<u16>,
    pub guest_endpoints: BTreeMap<String, GuestEndpoint>,
    /// Ready containers' loopback publication targets, keyed by
    /// [`port_endpoint_key`]. Independent of HTTP probes: a published port
    /// needs a running (and, when declared, healthy) owned container.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub port_endpoints: BTreeMap<String, GuestEndpoint>,
    pub storage_references: Value,
}
/// Service names are Compose identifiers and never contain `:`.
pub(super) fn port_endpoint_key(service: &str, target: u16) -> String {
    format!("{service}:{target}")
}
fn labels(owner: &str, run: &str, namespace: &str, plan: &str, resource: &Resource) -> Value {
    json!({"io.hack-local.owner":owner,"io.hack-local.graph":run,"io.hack-local.namespace":namespace,"io.hack-local.plan":plan,"io.hack-local.kind":resource.kind.word(),"io.hack-local.resource":resource.key})
}
fn expected_labels(receipt: &Receipt, resource: &Resource) -> Value {
    if let Some(cache) = &resource.cache {
        return cache.labels(&receipt.owner, &resource.key);
    }
    labels(
        &receipt.owner,
        &receipt.run,
        &receipt.namespace,
        &receipt.plan_id,
        resource,
    )
}
/// A lost checkout mapping is not evidence that a project has no pool data.
/// Inspect retained journals without booting or connecting to the pool.
pub(super) fn has_pool_history(
    candidate: &Candidate,
    namespace: &str,
) -> Result<bool, CandidateError> {
    let parent = candidate.state_root.join("run/graphs");
    for run in storage_inventory::runs(&parent)? {
        let receipt: Receipt = state::read(&parent.join(&run).join("state.json"))?;
        if receipt.run != run || receipt.version != 1 || !hex(&receipt.namespace, 64) {
            return Err(error(
                "graph_storage_inventory",
                "Cannot identify a retained pool project.",
            ));
        }
        if receipt.namespace == namespace {
            return Ok(true);
        }
    }
    #[cfg(feature = "native-config-plan")]
    {
        native::has_history(candidate, namespace)
    }

    // A runtime built without the authored compiler cannot verify its receipts.
    #[cfg(not(feature = "native-config-plan"))]
    Ok(["run/native-graphs", "run/native-graph-archive"]
        .iter()
        .any(|root| {
            !fs::symlink_metadata(candidate.state_root.join(root))
                .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
        }))
}

fn directory(candidate: &Candidate, run: &str) -> Result<PathBuf, CandidateError> {
    if !hex(run, 32) {
        return Err(error(
            "graph_run_id",
            "Graph attempt ID must be 32 lowercase hexadecimal characters.",
        ));
    }
    Ok(candidate.state_root.join("run/graphs").join(run))
}
/// Whether a native-format run keeps a journal under this run id, live or in
/// the bounded history of removed runs (`run/native-graph-archive`): a removed
/// run moves there once other runs are created, and a caller holding only its
/// id (a shared HTTPS lease still to release) must keep reading it as
/// native-format. Anything other than a confirmed absence counts as present.
fn native_journal_exists(candidate: &Candidate, run: &std::ffi::OsStr) -> bool {
    ["run/native-graphs", "run/native-graph-archive"]
        .iter()
        .any(|parent| {
            !fs::symlink_metadata(candidate.state_root.join(parent).join(run))
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        })
}
/// Whether a Compose-format run keeps a journal under this run id. Anything
/// other than a confirmed absence counts as present.
#[cfg(feature = "native-config-plan")]
pub(super) fn compose_journal_exists(candidate: &Candidate, run: &str) -> bool {
    !fs::symlink_metadata(candidate.state_root.join("run/graphs").join(run))
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}
fn inspect_resource(
    engine: &impl Inspection,
    receipt: &Receipt,
    resource: &Resource,
) -> Result<Option<Value>, CandidateError> {
    let path = format!(
        "/v1.53/{}/{}{}",
        resource.kind.collection(),
        resource.id.as_deref().unwrap_or(&resource.name),
        if resource.kind == Kind::Container {
            "/json"
        } else {
            ""
        }
    );
    let value = match engine.get(&path) {
        Ok(v) => v,
        Err(e) if e.code == "engine_not_found" => return Ok(None),
        Err(e) => return Err(e),
    };
    verify_resource_identity(receipt, resource, &value)?;
    Ok(Some(value))
}
// Container layer contents never authorize cleanup: both writable and read-only
// roots use the same immutable identity, labels, name and image checks.
fn verify_resource_identity(
    receipt: &Receipt,
    resource: &Resource,
    value: &Value,
) -> Result<(), CandidateError> {
    let observed_labels = if resource.kind == Kind::Container {
        &value["Config"]["Labels"]
    } else {
        &value["Labels"]
    };
    let expected = expected_labels(receipt, resource);
    if !expected
        .as_object()
        .expect("labels")
        .iter()
        .all(|(k, v)| observed_labels.get(k) == Some(v))
    {
        return Err(error(
            "graph_foreign_resource",
            "Recorded graph name resolves to foreign ownership labels.",
        ));
    }
    if resource.kind != Kind::Volume {
        let id = value["Id"].as_str().filter(|v| hex(v, 64)).ok_or_else(|| {
            error(
                "graph_resource_identity",
                "Resource has no valid immutable identity.",
            )
        })?;
        if resource
            .id
            .as_deref()
            .is_some_and(|expected| expected != id)
        {
            return Err(error(
                "graph_resource_identity",
                "Recorded resource identity changed.",
            ));
        }
    }
    let actual_name = value["Name"]
        .as_str()
        .unwrap_or_default()
        .trim_start_matches('/');
    if actual_name != resource.name
        || (resource.kind == Kind::Container
            && value["Image"].as_str() != resource.image.as_deref())
        || (resource.kind == Kind::Volume && value["Driver"] != "local")
        || (resource.kind == Kind::Network
            && (value["Driver"] != "bridge" || value["Internal"] != !resource.outbound))
    {
        return Err(error(
            "graph_resource_identity",
            "Owned resource type, name or pinned image differs.",
        ));
    }
    Ok(())
}
fn observation(value: &Value) -> Result<Observation, CandidateError> {
    let state = &value["State"];
    // A restarting container keeps its previous exit facts (including OOM) while
    // the engine waits to start the next incarnation. Callers decide whether the
    // receipt admits this state; see `probes::observe`.
    if state["Restarting"] == true {
        if state["Running"] != true || state["Pid"] != 0 || state["Dead"] == true {
            return Err(error("graph_state", "Unexpected owned service state."));
        }
        return Ok(Observation::Restarting);
    }
    if state["Dead"] == true || state["OOMKilled"] == true {
        return Ok(Observation::Dead);
    }
    if state["Paused"] == true {
        if state["Running"] != true {
            return Err(error("graph_state", "Unexpected owned service state."));
        }
        return Ok(Observation::Paused);
    }
    if state["Running"] == true {
        let health = match state["Health"]["Status"].as_str() {
            None => Health::None,
            Some("starting") => Health::Starting,
            Some("healthy") => Health::Healthy,
            Some("unhealthy") => Health::Unhealthy,
            _ => return Err(error("graph_state", "Unknown owned service health state.")),
        };
        return Ok(Observation::Running { health });
    }
    match state["Status"].as_str() {
        Some("created") => Ok(Observation::Created),
        Some("exited") => Ok(Observation::Exited {
            code: state["ExitCode"]
                .as_i64()
                .ok_or_else(|| error("graph_state", "Missing service exit code."))?,
        }),
        _ => Err(error("graph_state", "Unexpected owned service state.")),
    }
}
fn check_network_intent(
    engine: &Engine<'_>,
    resources: &BTreeMap<String, Resource>,
) -> Result<(), CandidateError> {
    check_network_request(engine.guest().network_intent(), resources)
}
fn check_network_request(
    intent: &super::NetworkIntent,
    resources: &BTreeMap<String, Resource>,
) -> Result<(), CandidateError> {
    if resources.values().any(|r| r.outbound)
        && *intent != super::NetworkIntent::Internet
        && !matches!(intent, super::NetworkIntent::ApprovedHosts { cidrs, .. } if !cidrs.is_empty())
    {
        return Err(error(
            "graph_network_intent",
            "Outbound graph networks require an internet or explicitly approved-host pool.",
        ));
    }
    Ok(())
}

/// Run two independent fallible operations concurrently when `parallel` is true,
/// preserving deterministic first-error precedence. When `parallel` is false
/// (such as deterministic fixture tests), run `first` then `second` serially so
/// scripted request sequences remain unchanged.
fn overlap_pair<A, B, E>(
    parallel: bool,
    first: impl FnOnce() -> Result<A, E>,
    second: impl FnOnce() -> Result<B, E> + Send,
    panic_error: impl FnOnce() -> E,
) -> Result<(A, B), E>
where
    B: Send,
    E: Send,
{
    if !parallel {
        let a = first()?;
        let b = second()?;
        return Ok((a, b));
    }
    let (res_a, res_b) = std::thread::scope(|scope| {
        match std::thread::Builder::new()
            .name("graph_overlap".into())
            .spawn_scoped(scope, second)
        {
            Ok(handle) => {
                let a = first();
                let b = handle.join().unwrap_or_else(|_| Err(panic_error()));
                (a, b)
            }
            Err(_) => {
                let a = first();
                let b = Err(panic_error());
                (a, b)
            }
        }
    });
    Ok((res_a?, res_b?))
}

/// Run read-only pre-checks for `retained` (restore) and `regular` (create)
/// storage keys. When `parallel` is true and both groups are non-empty, both
/// groups share bounded `MAX_WAVE_CONCURRENCY` waves so a restore graph's
/// retained-volume checks overlap with its new-network absence check while
/// preserving retained-first error precedence and main-thread `prepare_retained`.
fn precheck_storage_batch(
    retained: &[String],
    regular: &[String],
    parallel: bool,
    check_cancelled: &impl Fn() -> Result<(), CandidateError>,
    check_retained: &(impl Fn(&str) -> Result<(), CandidateError> + Sync),
    prepare_retained: &mut impl FnMut(&str) -> Result<(), CandidateError>,
    check_regular: &(impl Fn(&str) -> Result<(), CandidateError> + Sync),
) -> Result<(), CandidateError> {
    if !parallel || retained.is_empty() || regular.is_empty() {
        for chunk in retained.chunks(execution::MAX_WAVE_CONCURRENCY) {
            check_cancelled()?;
            let outcomes: Vec<Result<(), CandidateError>> = run_scoped_batch(
                "storage_retained",
                chunk,
                |err| {
                    Err(error(
                        "graph_data_missing",
                        format!("Retained storage check worker spawn failed: {err}"),
                    ))
                },
                || {
                    Err(error(
                        "graph_data_missing",
                        "Retained storage check worker panicked.",
                    ))
                },
                |key| check_retained(key),
            );
            for outcome in outcomes {
                outcome?;
            }
            for key in chunk {
                prepare_retained(key)?;
            }
        }
        for chunk in regular.chunks(execution::MAX_WAVE_CONCURRENCY) {
            check_cancelled()?;
            let outcomes: Vec<Result<(), CandidateError>> = run_scoped_batch(
                "storage_precheck",
                chunk,
                |err| {
                    Err(error(
                        "graph_resource_exists",
                        format!("Storage pre-check worker spawn failed: {err}"),
                    ))
                },
                || {
                    Err(error(
                        "graph_resource_exists",
                        "Storage pre-check worker panicked.",
                    ))
                },
                |key| check_regular(key),
            );
            for outcome in outcomes {
                outcome?;
            }
        }
        return Ok(());
    }
    #[derive(Clone, Copy)]
    enum StoragePrecheckKind {
        Retained,
        Regular,
    }
    let items: Vec<(StoragePrecheckKind, &str)> = retained
        .iter()
        .map(|key| (StoragePrecheckKind::Retained, key.as_str()))
        .chain(
            regular
                .iter()
                .map(|key| (StoragePrecheckKind::Regular, key.as_str())),
        )
        .collect();
    let mut first_regular_error: Option<CandidateError> = None;
    for chunk in items.chunks(execution::MAX_WAVE_CONCURRENCY) {
        check_cancelled()?;
        let outcomes: Vec<Result<(), CandidateError>> = run_scoped_batch(
            "storage_precheck",
            chunk,
            |err| {
                Err(error(
                    "graph_resource_exists",
                    format!("Storage pre-check worker spawn failed: {err}"),
                ))
            },
            || {
                Err(error(
                    "graph_resource_exists",
                    "Storage pre-check worker panicked.",
                ))
            },
            |&(kind, key)| match kind {
                StoragePrecheckKind::Retained => check_retained(key),
                StoragePrecheckKind::Regular => check_regular(key),
            },
        );
        let mut retained_to_prepare = Vec::new();
        for (&(kind, key), outcome) in chunk.iter().zip(outcomes) {
            match (kind, outcome) {
                (StoragePrecheckKind::Retained, Ok(())) => retained_to_prepare.push(key),
                (StoragePrecheckKind::Retained, Err(err)) => return Err(err),
                (StoragePrecheckKind::Regular, Ok(())) => {}
                (StoragePrecheckKind::Regular, Err(err)) => {
                    if first_regular_error.is_none() {
                        first_regular_error = Some(err);
                    }
                }
            }
        }
        for key in retained_to_prepare {
            prepare_retained(key)?;
        }
    }
    if let Some(err) = first_regular_error {
        return Err(err);
    }
    Ok(())
}

fn same_resource_bindings(
    requested: &BTreeMap<String, Resource>,
    retained: &BTreeMap<String, Resource>,
) -> bool {
    requested.len() == retained.len()
        && requested.iter().all(|(key, resource)| {
            retained.get(key).is_some_and(|old| {
                old.kind == resource.kind
                    && old.key == resource.key
                    && old.name == resource.name
                    && old.image == resource.image
                    && old.cache == resource.cache
                    && old.outbound == resource.outbound
                    && old.routing == resource.routing
                    && old.loopback_ports == resource.loopback_ports
                    && old.restart_policy == resource.restart_policy
                    && (old.networks == resource.networks
                        // Old receipts predate attachment persistence and admitted at most
                        // one network. The caller also requires the unchanged plan identity.
                        || (old.networks.is_none()
                            && resource.networks.as_ref().is_some_and(|v| v.len() <= 1)))
            })
        })
}

/// Receipt-load bound for loopback publication intent: containers only, unique
/// non-zero host ports graph-wide, and the admission budget.
/// Restart authority exists only on containers, never alongside an
/// incarnation-bound cache or non-routed probe, or a completion
/// goal that cannot retry. A resource without a policy is always valid here.
fn restart_policy_valid(resource: &Resource, probed: bool, readiness: Option<&Condition>) -> bool {
    resource.restart_policy.as_ref().is_none_or(|policy| {
        resource.kind == Kind::Container
            && policy.valid()
            && resource.cache.is_none()
            && (!probed || resource.routing.is_some())
            && (readiness != Some(&Condition::Completed)
                || matches!(policy, restart_policy::RestartPolicy::OnFailure { .. }))
    })
}
fn loopback_ports_valid(resources: &BTreeMap<String, Resource>) -> bool {
    let mut host_ports = BTreeSet::new();
    resources.values().all(|resource| {
        (resource.loopback_ports.is_empty() || resource.kind == Kind::Container)
            && resource
                .loopback_ports
                .windows(2)
                .all(|pair| pair[0] < pair[1])
            && resource.loopback_ports.iter().all(|port| {
                port.host_port != 0 && port.target != 0 && host_ports.insert(port.host_port)
            })
    }) && host_ports.len() <= config::MAX_LOOPBACK_PORTS
}

fn network_bindings_valid(resources: &BTreeMap<String, Resource>) -> bool {
    let network_count = resources
        .values()
        .filter(|r| r.kind == Kind::Network)
        .count();
    resources.values().all(|resource| {
        let Some(networks) = &resource.networks else {
            return resource.kind != Kind::Container || network_count <= 1;
        };
        resource.kind == Kind::Container
            && networks.len() <= MAX_NETWORKS
            && networks.iter().collect::<BTreeSet<_>>().len() == networks.len()
            && networks.iter().all(|name| {
                resources
                    .get(&format!("network:{name}"))
                    .is_some_and(|network| network.kind == Kind::Network && network.key == *name)
            })
    })
}

fn resource_counts_fit(resources: &BTreeMap<String, Resource>) -> bool {
    [
        (Kind::Container, MAX_SERVICES),
        (Kind::Network, MAX_NETWORKS),
        (Kind::Volume, MAX_VOLUMES),
    ]
    .into_iter()
    .all(|(kind, limit)| {
        resources
            .values()
            .filter(|resource| resource.kind == kind)
            .count()
            <= limit
    })
}

fn load(
    candidate: &Candidate,
    engine: &Engine<'_>,
    run: &str,
) -> Result<(Receipt, PathBuf), CandidateError> {
    load_at(
        directory(candidate, run)?,
        run,
        engine.guest().incarnation(),
    )
}

// Validation is identical for normal active loads and confirmation-only archives.
fn load_at(
    root: PathBuf,
    run: &str,
    incarnation: &str,
) -> Result<(Receipt, PathBuf), CandidateError> {
    state::check_private_directory(&root)?;
    let receipt: Receipt = state::read(&root.join("state.json"))?;
    if receipt
        .startup_failure
        .as_ref()
        .is_some_and(|failure| !failure.valid(&receipt))
        || receipt.version != 1
        || receipt.run != run
        || receipt.owner != incarnation
        || !hex(&receipt.namespace, 64)
        || !hex(&receipt.plan_id, 64)
        || receipt.input_plan_id.as_ref().is_some_and(|plan| {
            !hex(plan, 64) || receipt.normalized_input.is_none()
        })
        || receipt
            .normalized_input
            .as_ref()
            .is_some_and(|input| !input.valid(&receipt.namespace))
        || receipt.source.as_ref().is_some_and(|s| {
            !s.valid()
                || s.live.as_ref().is_some_and(|live| {
                    live.workspace.namespace != receipt.namespace
                        || live.workspace.provider_incarnation != receipt.owner
                })
        })
        || receipt
            .relay_cleanup
            .as_ref()
            .is_some_and(|marker| !marker.valid())
        || receipt
            .relay_startup
            .as_ref()
            .is_some_and(|s| !s.valid(&receipt))
        || receipt
            .resources
            .values()
            .any(|r| r.outbound && r.kind != Kind::Network)
        || receipt.resources.is_empty()
        || (!receipt.extending.is_empty()
            && (!matches!(receipt.phase.as_str(), "ready-observed" | "cleanup-intent" | "reconciled-cleanup-only")
                || !receipt.extending.iter().all(|service| receipt.readiness.contains_key(service))))
        || !resource_counts_fit(&receipt.resources)
        || !network_bindings_valid(&receipt.resources)
        || receipt.resources.values().any(|resource| {
            resource.routing.as_ref().is_some_and(|route| {
                resource.kind != Kind::Container || !routes::valid_intent(route)
            })
        })
        || !loopback_ports_valid(&receipt.resources)
        || !receipt.resources.values().all(|resource| {
            restart_policy_valid(
                resource,
                receipt.probes.contains_key(&resource.key),
                receipt.readiness.get(&resource.key),
            )
        })
        || ![
            "preparing",
            "ready-observed",
            "failed-retained",
            "cleanup-intent",
            "removed",
            "stopped-data-retained",
            "restarting",
            "restoring",
            "reconciled-cleanup-only",
            STARTED_OBSERVED,
            SLEEP_INTENT,
            SLEEPING,
            WAKE_INTENT,
        ]
        .contains(&receipt.phase.as_str())
        // A started graph records which start it is, and only a started graph does:
        // every other phase change clears it (`Receipt::set_phase`).
        || (receipt.phase == STARTED_OBSERVED) != receipt.started_from.is_some()
        || receipt
            .started_from
            .as_deref()
            .is_some_and(|from| !START_PHASES.contains(&from))
    {
        return Err(error(
            "graph_receipt",
            "Graph receipt identity or budget differs.",
        ));
    }
    if receipt.readiness.len()
        != receipt
            .resources
            .values()
            .filter(|r| r.kind == Kind::Container)
            .count()
        || receipt
            .readiness
            .keys()
            .any(|name| !receipt.resources.contains_key(&format!("container:{name}")))
    {
        return Err(error(
            "graph_receipt",
            "Readiness goals do not match recorded services.",
        ));
    }
    for (key, r) in &receipt.resources {
        let prefix = format!("hkg-{run}-{}-", r.kind.word());
        if key != &format!("{}:{}", r.kind.word(), r.key)
            || !r.cache.as_ref().map_or_else(
                || {
                    r.name.strip_prefix(&prefix).is_some_and(|v| {
                        !v.is_empty() && v.len() <= 2 && v.bytes().all(|b| b.is_ascii_digit())
                    })
                },
                |cache| r.kind == Kind::Volume && cache.valid() && r.name == cache.name(),
            )
            || (r.phase == "released" && r.cache.is_none())
            || r.id.as_deref().is_some_and(|id| !hex(id, 64))
            || (r.cleanup_observed_create && !r.has_cleanup_observed_id(&receipt.phase))
            || (r.kind == Kind::Container && !r.image.as_deref().is_some_and(image_id))
            || (r.kind != Kind::Container && r.image.is_some())
            || (r.kind == Kind::Volume && r.id.is_some())
            || ![
                "reserved",
                "create-intent",
                "created",
                "start-intent",
                "started",
                "uncertain",
                "restart-reserved",
                "absent",
                "released",
            ]
            .contains(&r.phase.as_str())
        {
            return Err(error("graph_receipt", "Malformed graph resource identity."));
        }
    }
    for resource in receipt.resources.values() {
        if resource
            .cache_provenance
            .as_ref()
            .is_some_and(|p| !p.valid(&receipt, resource))
        {
            return Err(error("graph_receipt", "Malformed cache provenance."));
        }
    }
    initializer_cache::validate_receipt(&receipt)?;
    probes::validate(&receipt)?;
    Ok((receipt, root))
}

pub struct RunOptions<'a> {
    /// Explicitly consume an acknowledged mutable directory workspace.
    pub live_source: bool,
    pub shared_source: bool,
    /// Explicit guest page/dentry cache release after selected fresh initializers.
    pub release_initializer_cache: BTreeSet<String>,
    /// Admit reviewed route intent; this does not itself publish an HTTPS route.
    pub routing_enrolled: bool,
    /// Admit reviewed loopback TCP `ports`. Only the foreground owner, which
    /// starts and retires the host publishers, may set this.
    pub loopback_ports: bool,
    pub project: PlanOptions<'a>,
    pub expected_plan: &'a str,
    pub source_revision: Option<&'a str>,
    pub non_secret_values: &'a BTreeMap<String, String>,
    pub readiness: &'a BTreeMap<String, Condition>,
    pub run_id: &'a str,
    pub timeout: Duration,
}
struct Session<'a, 's> {
    startup: Option<&'s mut dyn startup::Driver>,
    engine: Engine<'a>,
    root: PathBuf,
    receipt: Receipt,
    configs: BTreeMap<String, Value>,
    default_health_cadence: BTreeMap<String, config::DefaultHealthCadence>,
    expected_environment: BTreeMap<String, image_environment::Expected>,
    restarting: bool,
    fresh_cache_completion: bool,
    cache_initializers: BTreeMap<String, String>,
    environments: BTreeMap<String, super::environment::PendingEnvironment>,
    leases: BTreeMap<String, super::environment::EnvironmentLease>,
    launcher: Option<String>,
    /// What each probed service's latest unhealthy observation found, for its failure's
    /// diagnostic (HACK-2416).
    probe_findings: BTreeMap<String, crate::ProbeFinding>,
    /// At a readiness deadline: every service still below its goal, in execution
    /// order (see [`Driver::below_goal_at_deadline`]). Empty otherwise.
    below_goal: Vec<String>,
}
#[cfg(any(test, all(debug_assertions, target_os = "macos")))]
pub(super) fn fault_pause(
    root: &std::path::Path,
    run: &str,
    point: &str,
) -> Result<(), CandidateError> {
    if std::env::var("HACK_LOCAL_GRAPH_FAULT").as_deref() == Ok(point) {
        state::write(
            &root.join(format!("fault-{point}.json")),
            &json!({"point":point,"run":run}),
        )?;
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    Ok(())
}
#[cfg(all(any(test, debug_assertions), target_os = "macos"))]
pub(super) fn publisher_recovery_fault(
    candidate: &Candidate,
    run: &str,
    point: &str,
) -> Result<(), CandidateError> {
    fault_pause(&directory(candidate, run)?, run, point)
}
#[cfg(test)]
#[derive(Clone, Copy)]
struct ScopedSpawnFault {
    batch_name: &'static str,
    fail_on_index: usize,
}

#[cfg(test)]
thread_local! {
    /// The spawn fault the test on this thread armed. It belongs to that thread:
    /// a fault shared by the process was taken by whichever test ran a batch of
    /// the armed name first, so two tests that run in one process failed as a
    /// pair (HACK-3002).
    static SCOPED_SPAWN_FAULT: std::cell::Cell<Option<ScopedSpawnFault>> = const { std::cell::Cell::new(None) };
}

/// Fail the worker spawn at `fail_on_index` of the next batch named `batch_name`
/// that `action` runs on this thread.
#[cfg(test)]
pub(super) fn with_scoped_spawn_failure_at<T>(
    batch_name: &'static str,
    fail_on_index: usize,
    action: impl FnOnce() -> T,
) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            SCOPED_SPAWN_FAULT.set(None);
        }
    }
    SCOPED_SPAWN_FAULT.set(Some(ScopedSpawnFault {
        batch_name,
        fail_on_index,
    }));
    let _reset = Reset;
    action()
}

/// Execute `items` concurrently in a scoped worker batch using fallible OS thread
/// creation (`Builder::spawn_scoped`). Single-item batches run inline without
/// spawning. If creating a later worker fails, no further workers are spawned for
/// remaining items, every already-launched worker is still joined to completion so
/// in-flight effects settle before returning, and unspawned items receive
/// `on_spawn_error`.
pub(super) fn run_scoped_batch<T, R, F, E, P>(
    batch_name: &'static str,
    items: &[T],
    on_spawn_error: E,
    on_panic: P,
    work: F,
) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
    E: Fn(&std::io::Error) -> R,
    P: Fn() -> R,
{
    if items.is_empty() {
        return Vec::new();
    }
    if items.len() == 1 {
        return vec![work(&items[0])];
    }
    #[cfg(test)]
    let fail_at = match SCOPED_SPAWN_FAULT.get() {
        Some(fault) if fault.batch_name == batch_name => {
            SCOPED_SPAWN_FAULT.set(None);
            Some(fault.fail_on_index)
        }
        _ => None,
    };
    std::thread::scope(|scope| {
        enum Slot<'scope, R> {
            Spawned(std::thread::ScopedJoinHandle<'scope, R>),
            Failed(std::io::Error),
        }
        let mut slots = Vec::with_capacity(items.len());
        let mut first_spawn_error: Option<std::io::ErrorKind> = None;
        for (index, item) in items.iter().enumerate() {
            #[cfg(not(test))]
            let _ = index;
            if let Some(kind) = first_spawn_error {
                slots.push(Slot::Failed(std::io::Error::new(
                    kind,
                    "skipped worker spawn after earlier worker spawn failure",
                )));
                continue;
            }
            #[cfg(test)]
            if fail_at == Some(index) {
                let err = std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    format!("injected scoped worker spawn failure at {batch_name}[{index}]"),
                );
                first_spawn_error = Some(err.kind());
                slots.push(Slot::Failed(err));
                continue;
            }
            match std::thread::Builder::new()
                .name(batch_name.into())
                .spawn_scoped(scope, || work(item))
            {
                Ok(handle) => slots.push(Slot::Spawned(handle)),
                Err(err) => {
                    first_spawn_error = Some(err.kind());
                    slots.push(Slot::Failed(err));
                }
            }
        }
        slots
            .into_iter()
            .map(|slot| match slot {
                Slot::Spawned(handle) => handle.join().unwrap_or_else(|_| on_panic()),
                Slot::Failed(err) => on_spawn_error(&err),
            })
            .collect()
    })
}

pub(super) fn has_pending_journal(root: &std::path::Path) -> Result<bool, CandidateError> {
    match fs::symlink_metadata(root.join("state.pending")) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(error("graph_journal_uncertain", err.to_string())),
    }
}

impl Session<'_, '_> {
    #[cfg(test)]
    fn fault_pause(&self, point: &str) -> Result<(), CandidateError> {
        fault_pause(&self.root, &self.receipt.run, point)
    }
    /// Persist `failed-retained` unless an interrupted `state.pending` journal is
    /// already present on disk. When a prior receipt write created `state.pending`
    /// and failed during write, fsync, or rename, leave the pending file untouched
    /// for journal reconciliation and preserve the original durability error rather
    /// than colliding with `AlreadyExists`.
    fn retain_failed_receipt(&mut self) -> Result<(), CandidateError> {
        if has_pending_journal(&self.root)? {
            return Ok(());
        }
        self.receipt.set_phase("failed-retained");
        self.save()
    }
    /// Before a failure replaces the receipt's phase: keep the failure-after-started
    /// record, only for an owner whose `up` returned at started.
    fn record_after_started(&self, failure: &CandidateError) {
        record_failure_after_started(
            self.startup.as_deref(),
            &self.root,
            &self.receipt,
            failure,
            &self.below_goal,
        );
    }
    fn observe_service(
        engine: &Engine<'_>,
        receipt: &Receipt,
        configs: &BTreeMap<String, Value>,
        expected_environment: &BTreeMap<String, image_environment::Expected>,
        service: &str,
    ) -> Result<(Observation, Option<crate::ProbeFinding>), CandidateError> {
        let resource = &receipt.resources[&format!("container:{service}")];
        if !engine.is_fixture_active()
            && receipt
                .probes
                .get(service)
                .is_some_and(|probe| probe.exec_id.is_some())
            && let Some(container_id) = resource.id.as_deref()
        {
            // Overlap the three independent read-only Docker HTTP fetches (container inspect,
            // probe exec inspect, and probe status archive) into one concurrent round-trip,
            // while still checking container existence, config, state, and exec identity in
            // strict fail-closed order before reading the sample.
            let (container_res, exec_res, sample_res) = std::thread::scope(|scope| {
                let exec_handle = scope.spawn(|| probes::exec(engine, receipt, service));
                let sample_handle = scope.spawn(|| engine.probe_status(container_id));
                let container_res = inspect_resource(engine, receipt, resource);
                let exec_res = exec_handle.join().unwrap_or_else(|_| {
                    Err(error(
                        "graph_probe_identity",
                        "Probe exec observation worker terminated unexpectedly.",
                    ))
                });
                let sample_res = sample_handle.join().unwrap_or_else(|_| {
                    Err(error(
                        "graph_probe_identity",
                        "Probe status observation worker terminated unexpectedly.",
                    ))
                });
                (container_res, exec_res, sample_res)
            });
            let value = container_res?
                .ok_or_else(|| error("graph_resource_missing", "Owned service disappeared."))?;
            if let Some(config) = configs.get(service) {
                Self::verify_config(
                    receipt,
                    service,
                    config,
                    &expected_environment[service],
                    &value,
                )?;
            }
            return probes::observe_prefetched_finding(
                receipt, service, &value, exec_res, sample_res,
            );
        }
        let value = inspect_resource(engine, receipt, resource)?
            .ok_or_else(|| error("graph_resource_missing", "Owned service disappeared."))?;
        if let Some(config) = configs.get(service) {
            Self::verify_config(
                receipt,
                service,
                config,
                &expected_environment[service],
                &value,
            )?;
        }
        probes::observe_finding(engine, receipt, service, &value)
    }
    // Pure create/inspect gate: explicit compiled inputs keep it testable without
    // constructing a provider lease or a live guest engine.
    fn verify_config(
        receipt: &Receipt,
        service: &str,
        expected: &Value,
        environment: &image_environment::Expected,
        inspected: &Value,
    ) -> Result<(), CandidateError> {
        image_environment::verify(environment, &inspected["Config"]["Env"])?;
        for (key, value) in expected.as_object().expect("compiled config") {
            if key == "Env" {
                continue;
            }
            let actual = if key == "HostConfig" {
                &inspected["HostConfig"]
            } else if key == "NetworkingConfig" {
                continue;
            } else {
                &inspected["Config"][key]
            };
            let compatible;
            let value = if key == "Healthcheck" {
                compatible = startup_compatible(value, actual);
                &compatible
            } else {
                value
            };
            if let Some(path) = mismatch(value, actual, key) {
                return Err(CandidateError::new(
                    "graph_config_mismatch",
                    format!("Owned container differs at compiled field {path}; values omitted."),
                ));
            }
        }
        if let Some(networks) = expected["NetworkingConfig"]["EndpointsConfig"].as_object() {
            let actual = inspected["NetworkSettings"]["Networks"]
                .as_object()
                .ok_or_else(|| {
                    error(
                        "graph_config_mismatch",
                        "Owned network attachments are missing.",
                    )
                })?;
            if networks.keys().collect::<BTreeSet<_>>() != actual.keys().collect::<BTreeSet<_>>() {
                return Err(error(
                    "graph_config_mismatch",
                    "Owned network attachments differ from the compiled selection.",
                ));
            }
            for network in networks.keys() {
                let resource = receipt
                    .resources
                    .values()
                    .find(|resource| resource.kind == Kind::Network && resource.name == *network)
                    .ok_or_else(|| {
                        error(
                            "graph_config_mismatch",
                            "Compiled network is not recorded as owned.",
                        )
                    })?;
                let id = resource.id.as_deref().ok_or_else(|| {
                    error(
                        "graph_config_mismatch",
                        "Owned network identity is missing.",
                    )
                })?;
                let observed = actual[network]["NetworkID"].as_str();
                if observed != Some(id)
                    && !(inspected["State"]["Running"] != true && observed == Some(""))
                {
                    return Err(error(
                        "graph_config_mismatch",
                        "Owned network identity changed.",
                    ));
                }
                if !config::endpoint_aliases_present(
                    service,
                    &networks[network],
                    &inspected["NetworkSettings"]["Networks"][network],
                ) {
                    return Err(error(
                        "graph_config_mismatch",
                        "Owned network alias is missing.",
                    ));
                }
            }
        } else if inspected["NetworkSettings"]["Networks"]
            .as_object()
            .is_some_and(|v| v.keys().any(|key| key != "none"))
        {
            return Err(error(
                "graph_config_mismatch",
                "Network-isolated container has unexpected attachments.",
            ));
        }
        Ok(())
    }
    /// The start loop's wait between passes: woken by an engine event for one of
    /// this run's containers, else the whole pass interval (see `engine::changes`).
    fn engine_changes(&self) -> crate::provider::engine::changes::EngineChanges {
        use crate::provider::engine::changes::EngineChanges;
        self.engine.guest().engine_socket().map_or_else(
            |_| EngineChanges::sleeping(),
            |socket| EngineChanges::follow(&socket, &self.receipt.run),
        )
    }
    fn save(&self) -> Result<(), CandidateError> {
        state::write(&self.root.join("state.json"), &self.receipt)
    }
    fn reserve(&mut self, key: &str, phase: &str) -> Result<(), CandidateError> {
        self.receipt
            .resources
            .get_mut(key)
            .ok_or_else(|| error("graph_service", "Unknown graph service."))?
            .phase = phase.into();
        self.save()?;
        one_off::record_effect(&self.root, key, &self.receipt.resources[key])
    }

    fn resumes_container(&self, service: &str) -> bool {
        self.receipt.extending.contains(service)
            && self.receipt.resources[&format!("container:{service}")]
                .id
                .is_some()
    }
    fn create_resources(&mut self, retain_data: bool) -> Result<(), CandidateError> {
        let mut created_volumes = BTreeSet::new();
        let keys: Vec<_> = self
            .receipt
            .resources
            .iter()
            .filter(|(_, r)| r.kind != Kind::Container)
            .map(|(k, _)| k.clone())
            .collect();
        self.create_storage_resources(&keys, retain_data, &mut created_volumes)?;
        self.apply_created_volume_cadence(&created_volumes);
        Ok(())
    }

    pub(super) fn create_storage_resources(
        &mut self,
        keys: &[String],
        retain_data: bool,
        created_volumes: &mut BTreeSet<String>,
    ) -> Result<(), CandidateError> {
        let preallocate_probes_enabled = !self.engine.is_fixture_active();
        self.create_storage_resources_with_preallocate(
            keys,
            retain_data,
            created_volumes,
            preallocate_probes_enabled,
        )
    }

    fn create_storage_resources_with_preallocate(
        &mut self,
        keys: &[String],
        retain_data: bool,
        created_volumes: &mut BTreeSet<String>,
        preallocate_probes_enabled: bool,
    ) -> Result<(), CandidateError> {
        if keys.is_empty() {
            return Ok(());
        }
        self.check_cancelled()?;
        let mut retained = Vec::new();
        let mut regular = Vec::new();
        let mut cached = Vec::new();
        for key in keys {
            let resource = &self.receipt.resources[key];
            if retain_data && plan_reconcile::retained_volume(resource) {
                retained.push(key.clone());
            } else if resource.cache.is_some() {
                cached.push(key.clone());
            } else {
                regular.push(key.clone());
            }
        }
        // Retained volumes (restore) and regular networks/volumes: overlap their
        // read-only pre-checks into shared bounded waves when live, while preserving
        // retained-first error precedence and main-thread `volume_subpaths::prepare`.
        precheck_storage_batch(
            &retained,
            &regular,
            !self.engine.is_fixture_active(),
            &|| self.check_cancelled(),
            &|key| {
                let resource = &self.receipt.resources[key];
                if inspect_resource(&self.engine, &self.receipt, resource)?.is_none() {
                    return Err(error(
                        "graph_data_missing",
                        "Retained data disappeared; restore will not recreate it.",
                    ));
                }
                cache_provenance::verify(&self.engine, &self.receipt, resource)
            },
            &mut |key| {
                volume_subpaths::prepare(
                    &self.engine,
                    &self.receipt,
                    &self.receipt.resources[key],
                    &self.configs,
                    false,
                )
            },
            &|key| {
                let resource = &self.receipt.resources[key];
                if inspect_resource(&self.engine, &self.receipt, resource)?.is_some() {
                    return Err(error(
                        "graph_resource_exists",
                        "Fresh graph cannot adopt an existing resource.",
                    ));
                }
                Ok(())
            },
        )?;
        // Regular networks & volumes: batch all into 1 `create-intent` commit (coalesced
        // with `allocation-intent` for fresh probes when live), create+inspect concurrently
        // in bounded chunks (overlapping fresh probe tmpfs allocation with the first chunk),
        // then 1 `created`/`allocated` commit.
        if !regular.is_empty() {
            self.check_cancelled()?;
            for key in &regular {
                self.receipt
                    .resources
                    .get_mut(key)
                    .ok_or_else(|| error("graph_service", "Unknown graph service."))?
                    .phase = "create-intent".into();
            }
            let preallocate_probes: Vec<String> = if preallocate_probes_enabled {
                self.receipt
                    .probes
                    .iter()
                    .filter(|(_, probe)| probe.phase == "reserved")
                    .map(|(name, _)| name.clone())
                    .collect()
            } else {
                Vec::new()
            };
            for name in &preallocate_probes {
                self.receipt
                    .probes
                    .get_mut(name)
                    .expect("fresh probe")
                    .phase = "allocation-intent".into();
            }
            self.save()?;
            let mut first_error = None;
            let mut any_created = false;
            let mut probes_allocated = false;
            for (chunk_idx, chunk) in regular.chunks(execution::MAX_WAVE_CONCURRENCY).enumerate() {
                if first_error.is_some() {
                    break;
                }
                if let Err(err) = self.check_cancelled() {
                    first_error = Some(err);
                    break;
                }
                let engine = &self.engine;
                let receipt = &self.receipt;
                let create_one = |key: &str| -> Result<Option<String>, CandidateError> {
                    let mut resource = receipt.resources[key].clone();
                    let labels = expected_labels(receipt, &resource);
                    let body = if resource.kind == Kind::Network {
                        json!({"Name":resource.name,"Driver":"bridge","Internal":!resource.outbound,"Labels":labels})
                    } else {
                        json!({"Name":resource.name,"Driver":"local","Labels":labels})
                    };
                    let value = engine.request(
                        Method::POST,
                        &format!("/v1.53/{}/create", resource.kind.collection()),
                        Some(&body),
                    )?;
                    let id = if resource.kind == Kind::Network {
                        Some(
                            value["Id"]
                                .as_str()
                                .filter(|v| hex(v, 64))
                                .ok_or_else(|| {
                                    error(
                                        "graph_resource_identity",
                                        "Missing created network identity.",
                                    )
                                })?
                                .to_owned(),
                        )
                    } else {
                        None
                    };
                    resource.id.clone_from(&id);
                    if inspect_resource(engine, receipt, &resource)?.is_none() {
                        return Err(error(
                            "graph_resource_missing",
                            "Created graph resource is missing.",
                        ));
                    }
                    Ok(id)
                };
                type ResourceOutcomes = Vec<Result<Option<String>, CandidateError>>;
                type ProbeOutcomes = Vec<Result<(), CandidateError>>;
                let (outcomes, probe_outcomes): (ResourceOutcomes, Option<ProbeOutcomes>) =
                    if chunk_idx == 0 && !preallocate_probes.is_empty() {
                        #[cfg(test)]
                        let root = &self.root;
                        let allocate_probe = |name: &str| -> Result<(), CandidateError> {
                            probes::execute(engine, receipt, name, "create")?;
                            #[cfg(test)]
                            fault_pause(root, &receipt.run, "probe-after-allocation")?;
                            Ok(())
                        };
                        std::thread::scope(|scope| {
                            let probe_handle = scope.spawn(|| {
                                let mut all = Vec::with_capacity(preallocate_probes.len());
                                for probe_chunk in
                                    preallocate_probes.chunks(execution::MAX_WAVE_CONCURRENCY)
                                {
                                    all.extend(run_scoped_batch(
                                        "probe_preallocate",
                                        probe_chunk,
                                        |err| {
                                            Err(error(
                                                "graph_probe_storage",
                                                format!(
                                                    "Probe preallocation worker spawn failed: {err}"
                                                ),
                                            ))
                                        },
                                        || {
                                            Err(error(
                                                "graph_probe_storage",
                                                "Probe preallocation worker panicked.",
                                            ))
                                        },
                                        |name| allocate_probe(name),
                                    ));
                                }
                                all
                            });
                            let outcomes = run_scoped_batch(
                                "storage_create",
                                chunk,
                                |err| {
                                    Err(error(
                                        "graph_resource_missing",
                                        format!("Storage create worker spawn failed: {err}"),
                                    ))
                                },
                                || {
                                    Err(error(
                                        "graph_resource_missing",
                                        "Storage create worker panicked.",
                                    ))
                                },
                                |key| create_one(key),
                            );
                            let probe_outcomes = probe_handle.join().unwrap_or_else(|_| {
                                vec![Err(error(
                                    "graph_probe_storage",
                                    "Probe preallocation worker panicked.",
                                ))]
                            });
                            (outcomes, Some(probe_outcomes))
                        })
                    } else {
                        (
                            run_scoped_batch(
                                "storage_create",
                                chunk,
                                |err| {
                                    Err(error(
                                        "graph_resource_missing",
                                        format!("Storage create worker spawn failed: {err}"),
                                    ))
                                },
                                || {
                                    Err(error(
                                        "graph_resource_missing",
                                        "Storage create worker panicked.",
                                    ))
                                },
                                |key| create_one(key),
                            ),
                            None,
                        )
                    };
                for (key, outcome) in chunk.iter().zip(outcomes) {
                    match outcome {
                        Ok(id) => {
                            let resource = self.receipt.resources.get_mut(key).expect("resource");
                            if let Some(id) = id {
                                resource.id = Some(id);
                            }
                            if let Err(err) = volume_subpaths::prepare(
                                &self.engine,
                                &self.receipt,
                                &self.receipt.resources[key],
                                &self.configs,
                                true,
                            ) {
                                if first_error.is_none() {
                                    first_error = Some(err);
                                }
                                continue;
                            }
                            let resource = self.receipt.resources.get_mut(key).expect("resource");
                            resource.phase = "created".into();
                            if resource.kind == Kind::Volume {
                                created_volumes.insert(resource.name.clone());
                            }
                            any_created = true;
                        }
                        Err(err) => {
                            if first_error.is_none() {
                                first_error = Some(err);
                            }
                        }
                    }
                }
                if let Some(probe_outcomes) = probe_outcomes {
                    for (name, outcome) in preallocate_probes.iter().zip(probe_outcomes) {
                        match outcome {
                            Ok(()) => {
                                self.receipt
                                    .probes
                                    .get_mut(name)
                                    .expect("fresh probe")
                                    .phase = "allocated".into();
                                probes_allocated = true;
                            }
                            Err(err) => {
                                if first_error.is_none() {
                                    first_error = Some(err);
                                }
                            }
                        }
                    }
                }
            }
            if any_created || probes_allocated {
                self.save()?;
            }
            if let Some(err) = first_error {
                return Err(err);
            }
        }
        // Cache volumes check global cache capacity and may adopt existing caches;
        // process sequentially in deterministic order.
        for key in cached {
            self.create_storage_resource(&key, retain_data, created_volumes)?;
        }
        Ok(())
    }

    fn create_storage_resource(
        &mut self,
        key: &str,
        retain_data: bool,
        created_volumes: &mut BTreeSet<String>,
    ) -> Result<(), CandidateError> {
        // Restore reattaches every settled volume. A volume still `reserved` never
        // received a create intent; it is created exclusively, never adopted.
        self.check_cancelled()?;
        let resource = self.receipt.resources[key].clone();
        if retain_data && plan_reconcile::retained_volume(&resource) {
            if inspect_resource(&self.engine, &self.receipt, &resource)?.is_none() {
                return Err(error(
                    "graph_data_missing",
                    "Retained data disappeared; restore will not recreate it.",
                ));
            }
            cache_provenance::verify(&self.engine, &self.receipt, &resource)?;
            volume_subpaths::prepare(&self.engine, &self.receipt, &resource, &self.configs, false)?;
            return Ok(());
        }
        if inspect_resource(&self.engine, &self.receipt, &resource)?.is_some() {
            if resource.cache.is_some() {
                volume_subpaths::prepare(
                    &self.engine,
                    &self.receipt,
                    &resource,
                    &self.configs,
                    false,
                )?;
                self.capture_cache_provenance(key, false)?;
                self.reserve(key, "created")?;
                return Ok(());
            }
            return Err(error(
                "graph_resource_exists",
                "Fresh graph cannot adopt an existing resource.",
            ));
        }
        if resource.cache.is_some() {
            let run_dir = self.engine.guest().candidate().state_root.join("run");
            check_cache_capacity(&self.engine, &self.receipt.owner, &run_dir)?;
        }
        self.check_cancelled()?;
        self.reserve(key, "create-intent")?;
        let labels = expected_labels(&self.receipt, &resource);
        let body = if resource.kind == Kind::Network {
            json!({"Name":resource.name,"Driver":"bridge","Internal":!resource.outbound,"Labels":labels})
        } else {
            json!({"Name":resource.name,"Driver":"local","Labels":labels})
        };
        let value = self.engine.request(
            Method::POST,
            &format!("/v1.53/{}/create", resource.kind.collection()),
            Some(&body),
        )?;
        if resource.kind == Kind::Network {
            self.receipt.resources.get_mut(key).expect("resource").id = Some(
                value["Id"]
                    .as_str()
                    .filter(|v| hex(v, 64))
                    .ok_or_else(|| {
                        error(
                            "graph_resource_identity",
                            "Missing created network identity.",
                        )
                    })?
                    .into(),
            );
        }
        if inspect_resource(&self.engine, &self.receipt, &self.receipt.resources[key])?.is_none() {
            return Err(error(
                "graph_resource_missing",
                "Created graph resource is missing.",
            ));
        }
        volume_subpaths::prepare(&self.engine, &self.receipt, &resource, &self.configs, true)?;
        self.capture_cache_provenance(key, true)?;
        self.reserve(key, "created")?;
        if resource.kind == Kind::Volume {
            created_volumes.insert(resource.name);
        }
        Ok(())
    }

    fn apply_created_volume_cadence(&mut self, created_volumes: &BTreeSet<String>) {
        if !created_volumes.is_empty() {
            for (service, cadence) in &self.default_health_cadence {
                cadence.apply(
                    self.configs.get_mut(service).expect("compiled service"),
                    created_volumes,
                );
            }
        }
    }
}

fn restart_health_cadence(
    context: &spec::Context<'_>,
    config: &mut Value,
    default_period: bool,
    inspected: &Value,
) -> Result<(), CandidateError> {
    let mut authored = config.clone();
    config::use_authored_health_cadence(&mut authored, default_period);
    let authored_spec = spec::of(&authored, context)?;
    // Only the exact create spec can select omitted timing fields; an
    // inherited image value alone cannot distinguish a cold create.
    if spec::verify_label(inspected, &authored_spec).is_ok() {
        *config = authored;
    }
    Ok(())
}

impl Driver for Session<'_, '_> {
    fn service_failure(&self, name: &str, observation: Observation) -> CandidateError {
        probes::service_failure_finding(
            "graph_service_failed",
            name,
            observation,
            self.receipt.probes.get(name).map(|probe| &probe.config),
            self.probe_findings.get(name).copied(),
        )
    }

    fn check_cancelled(&self) -> Result<(), CandidateError> {
        if let Some(startup) = &self.startup {
            startup.check_cancelled()?;
        }
        Ok(())
    }
    fn reports_started(&self) -> bool {
        self.startup
            .as_ref()
            .is_some_and(|startup| startup.reports_started())
    }
    fn below_goal_at_deadline(&mut self, services: &[&str]) {
        self.below_goal = services.iter().map(|&service| service.to_owned()).collect();
    }

    fn record(&mut self, event: Event<'_>) -> Result<(), CandidateError> {
        match event {
            Event::StartIntent { service } => {
                let key = format!("container:{service}");
                let resumed = self.resumes_container(service);
                if self.receipt.resources.get(&key).is_none_or(|r| {
                    r.phase
                        != if self.restarting {
                            "restart-reserved"
                        } else if resumed {
                            "started"
                        } else {
                            "reserved"
                        }
                }) {
                    return Err(error(
                        "graph_replay_refused",
                        "Existing service intent cannot be replayed.",
                    ));
                }
                // The durable intent write between a met gate and the create.
                let phase = if self.restarting || resumed {
                    "start-intent"
                } else {
                    "create-intent"
                };
                // A fresh service with managed values stages them right after this
                // write: its durable attachment marker goes in the same write
                // instead of a second one (see `start`).
                if !self.restarting && self.environments.contains_key(service) {
                    self.receipt.environment_attached = true;
                }
                crate::timings::measure_candidate(
                    crate::timings::Step::StartWaveRecord,
                    None,
                    |_| self.reserve(&key, phase),
                )
            }
            Event::Started { service } => self.reserve(&format!("container:{service}"), "started"),
            Event::StartUncertain { service } => {
                self.reserve(&format!("container:{service}"), "uncertain")
            }
            Event::Observed {
                service,
                observation: Observation::Exited { code: 0 },
            } => self.record_cache_completion(service),
            Event::Observed {
                service,
                observation,
            } if observation.failed() => {
                startup_failure::record(&mut self.receipt, service, observation)?;
                self.save()
            }
            Event::Observed { .. } => Ok(()),
            Event::ServiceReady { service } => {
                let Some(startup) = self.startup.as_mut() else {
                    return Ok(());
                };
                let id = self.receipt.resources[&format!("container:{service}")]
                    .id
                    .as_deref()
                    .ok_or_else(|| {
                        error(
                            "graph_resource_identity",
                            "A ready service has no confirmed container ID.",
                        )
                    })?;
                startup.service_ready_leased(&self.engine, &self.receipt, service, id)
            }
            Event::AllStarted => {
                record_all_started(&mut self.receipt, &self.root, self.startup.as_deref_mut())
            }
            Event::Ready => {
                if let Some(startup) = self.startup.as_mut() {
                    startup.verify(&self.engine, &mut self.receipt, &self.root)?;
                }
                if !self.receipt.extending.is_empty() {
                    // The extension still has to verify its publication set.
                    return Ok(());
                }
                self.receipt.set_phase("ready-observed");
                self.save()
            }
        }
    }
    fn start(&mut self, service: &str) -> Result<(), CandidateError> {
        self.check_cancelled()?;
        let key = format!("container:{service}");
        let resource = self.receipt.resources[&key].clone();
        if self.resumes_container(service) {
            let inspected =
                inspect_resource(&self.engine, &self.receipt, &resource)?.ok_or_else(|| {
                    error("graph_resource_missing", "Selected container disappeared.")
                })?;
            if resource.phase != "start-intent"
                || !matches!(observation(&inspected)?, Observation::Exited { .. })
            {
                return Err(error(
                    "graph_extend",
                    "Selected container is no longer stopped.",
                ));
            }
            restart_policy::verify_admitted(&resource, &inspected)?;
            self.reset_probe(service, "reset")?;
            self.check_cancelled()?;
            let id = resource.id.as_deref().ok_or_else(|| {
                error(
                    "graph_resource_identity",
                    "Selected container has no confirmed ID.",
                )
            })?;
            self.engine
                .request(Method::POST, &format!("/v1.53/containers/{id}/start"), None)?;
            return self.start_probe(service, id);
        }
        if self.restarting {
            if resource.phase != "start-intent" {
                return Err(error("graph_replay_refused", "Restart intent is missing."));
            }
            self.prepare_probe(service)?;
            let inspected = inspect_resource(&self.engine, &self.receipt, &resource)?
                .ok_or_else(|| error("graph_resource_missing", "Restart resource is missing."))?;
            Self::verify_config(
                &self.receipt,
                service,
                &self.configs[service],
                &self.expected_environment[service],
                &inspected,
            )?;
            let id = resource.id.as_deref().ok_or_else(|| {
                error(
                    "graph_replay_refused",
                    "Restart requires a confirmed immutable container ID.",
                )
            })?;
            crate::timings::measure(crate::timings::Step::ContainerStart, None, |_| {
                self.engine
                    .request(Method::POST, &format!("/v1.53/containers/{id}/start"), None)
            })?;
            self.start_probe(service, id)?;
            return Ok(());
        }
        if resource.phase != "create-intent" || resource.id.is_some() {
            return Err(error(
                "graph_replay_refused",
                "Container creation cannot be replayed.",
            ));
        }
        if crate::timings::measure_candidate(crate::timings::Step::ContainerInspect, None, |_| {
            inspect_resource(&self.engine, &self.receipt, &resource)
        })?
        .is_some()
        {
            return Err(error(
                "graph_resource_exists",
                "Fresh graph cannot adopt an existing container.",
            ));
        }
        // Identity of the compiled config before any per-run attachment.
        let span = crate::timings::start(crate::timings::Step::SpecDigest, None);
        let spec = spec::of(
            &self.configs[service],
            &spec::Context {
                resources: &self.receipt.resources,
                probe: self.receipt.probes.get(service),
                managed: self.environments.contains_key(service),
                relay: self
                    .receipt
                    .relay_startup
                    .as_ref()
                    .and_then(|startup| startup.services.get(service))
                    .map(|selected| selected.bindings.keys().cloned().collect())
                    .unwrap_or_default(),
                amd64_emulation: resource.amd64_emulation,
            },
        );
        if let Some(span) = span {
            spec::finish_span(span, &spec, &resource.name);
        }
        let spec = spec?;
        self.prepare_probe(service)?;
        if let Some(pending) = self.environments.remove(service) {
            // The marker is durable before any bound intent. It is normally already
            // in this service's start-intent write; only a caller that skipped it
            // pays a write of its own here.
            if !self.receipt.environment_attached {
                self.receipt.environment_attached = true;
                crate::timings::measure_candidate(
                    crate::timings::Step::StartWaveRecord,
                    None,
                    |_| self.save(),
                )?;
            }
            let (uid, gid) = launcher::identity(&self.configs[service])?;
            let (lease, path) =
                crate::timings::measure_candidate(crate::timings::Step::EnvStage, None, |_| {
                    let lease = pending.with_identity(uid, gid).stage_bound(
                        self.engine.guest(),
                        Some(super::environment_recovery::GraphBinding {
                            run: self.receipt.run.clone(),
                            container: resource.name.clone(),
                        }),
                    )?;
                    #[cfg(test)]
                    self.fault_pause("after-environment-stage")?;
                    let path = lease.verified_path_with_guest(self.engine.guest(), service)?;
                    Ok((lease, path))
                })?;
            let files = lease.file_mounts();
            let wraps = lease.wraps_process();
            self.leases.insert(service.into(), lease);
            let config = self.configs.get_mut(service).expect("service");
            if wraps {
                launcher::attach(
                    config,
                    &path,
                    self.launcher.as_deref().expect("prepared launcher"),
                )?;
            }
            launcher::attach_files(config, &files)?;
        }
        if let Some(startup) = &self.receipt.relay_startup {
            if let Some(selected) = startup.services.get(service) {
                startup::attach(
                    self.engine.guest().socket_layout(),
                    self.configs.get_mut(service).expect("service"),
                    selected,
                    &startup::guest_directory(&self.receipt.run, &selected.generation),
                    &startup::guest_executable(&self.receipt.run),
                )?;
            }
        }
        self.check_cancelled()?;
        let body = spec::stamped(&self.configs[service], &spec);
        let value =
            crate::timings::measure_candidate(crate::timings::Step::ContainerCreate, None, |_| {
                self.engine.request(
                    Method::POST,
                    &format!("/v1.53/containers/create?name={}", resource.name),
                    Some(&body),
                )
            })?;
        #[cfg(test)]
        self.fault_pause("after-create")?;
        let id = value["Id"]
            .as_str()
            .filter(|v| hex(v, 64))
            .ok_or_else(|| {
                error(
                    "graph_resource_identity",
                    "Missing created container identity.",
                )
            })?
            .to_owned();
        self.receipt.resources.get_mut(&key).expect("resource").id = Some(id.clone());
        self.reserve(&key, "created")?;
        let inspected =
            inspect_resource(&self.engine, &self.receipt, &self.receipt.resources[&key])?
                .ok_or_else(|| error("graph_resource_missing", "Created container is missing."))?;
        spec::verify_label(&inspected, &spec)?;
        Self::verify_config(
            &self.receipt,
            service,
            &self.configs[service],
            &self.expected_environment[service],
            &inspected,
        )?;
        self.reserve(&key, "start-intent")?;
        if let Some(lease) = self.leases.get(service) {
            lease.verified_path_with_guest(self.engine.guest(), service)?;
        }
        if let Some(startup) = self.startup.as_mut() {
            startup.verify(&self.engine, &mut self.receipt, &self.root)?;
        }
        self.check_cancelled()?;
        if let Some(startup) = self.startup.as_mut() {
            startup.before_start(&self.engine, service, &id)?;
        }
        crate::timings::measure(crate::timings::Step::ContainerStart, None, |_| {
            self.engine
                .request(Method::POST, &format!("/v1.53/containers/{id}/start"), None)
        })?;
        if let Some(startup) = self.startup.as_mut() {
            startup.started(
                &self.engine,
                &mut self.receipt,
                &self.root,
                &self.configs[service],
                service,
            )?;
        }
        self.start_probe(service, &id)?;
        #[cfg(test)]
        self.fault_pause("after-start")?;
        Ok(())
    }
    fn supports_parallel_waves(&self) -> bool {
        true
    }
    fn record_start_wave_intent(&mut self, services: &[&str]) -> Result<(), CandidateError> {
        if services.is_empty() {
            return Ok(());
        }
        // Validate every sibling before mutating any receipt field so a refusal is atomic.
        let mut modes = Vec::with_capacity(services.len());
        for &service in services {
            let key = format!("container:{service}");
            let resumed = self.resumes_container(service);
            let expected = if self.restarting {
                "restart-reserved"
            } else if resumed {
                "started"
            } else {
                "reserved"
            };
            if self
                .receipt
                .resources
                .get(&key)
                .is_none_or(|r| r.phase != expected)
            {
                return Err(error(
                    "graph_replay_refused",
                    "Existing service intent cannot be replayed.",
                ));
            }
            modes.push((key, resumed));
        }
        // Coalesce container intent, environment-attached marker, and fresh probe
        // allocation-intent for the entire wave into ONE atomic journal commit.
        for (&service, (key, resumed)) in services.iter().zip(&modes) {
            let phase = if self.restarting || *resumed {
                "start-intent"
            } else {
                "create-intent"
            };
            self.receipt
                .resources
                .get_mut(key)
                .expect("validated resource")
                .phase = phase.into();
            if !self.restarting && !*resumed {
                if self.environments.contains_key(service) {
                    self.receipt.environment_attached = true;
                }
                if let Some(probe) = self.receipt.probes.get_mut(service)
                    && probe.phase == "reserved"
                {
                    probe.phase = "allocation-intent".into();
                }
            }
        }
        crate::timings::measure_candidate(crate::timings::Step::StartWaveRecord, None, |_| {
            self.save()?;
            for (key, _) in &modes {
                one_off::record_effect(&self.root, key, &self.receipt.resources[key])?;
            }
            Ok(())
        })
    }
    fn start_wave(
        &mut self,
        services: &[&str],
    ) -> Result<Vec<execution::WaveStartOutcome>, CandidateError> {
        use execution::WaveStartOutcome;
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Mode {
            Fresh,
            Restart,
            Resume,
        }
        fn abort_single(
            len: usize,
            failed_index: usize,
            err: CandidateError,
        ) -> Result<Vec<WaveStartOutcome>, CandidateError> {
            let mut out: Vec<WaveStartOutcome> = (0..len)
                .map(|_| WaveStartOutcome::AbortedBeforeStart)
                .collect();
            if let Some(slot) = out.get_mut(failed_index) {
                *slot = WaveStartOutcome::Failed(err);
            }
            Ok(out)
        }
        if services.is_empty() {
            return Ok(Vec::new());
        }
        if let Err(err) = self.check_cancelled() {
            return abort_single(services.len(), 0, err);
        }
        let modes: Vec<Mode> = services
            .iter()
            .map(|service| {
                if self.restarting {
                    Mode::Restart
                } else if self.resumes_container(service) {
                    Mode::Resume
                } else {
                    Mode::Fresh
                }
            })
            .collect();
        // Phase 0: validate preconditions, compute fresh specs BEFORE probe/launcher/relay
        // mounts mutate `self.configs`, then attach probe mounts for fresh & restart services.
        let mut specs: Vec<Option<spec::Spec>> = vec![None; services.len()];
        for (idx, (&service, &mode)) in services.iter().zip(&modes).enumerate() {
            let key = format!("container:{service}");
            let resource = &self.receipt.resources[&key];
            match mode {
                Mode::Fresh => {
                    if resource.phase != "create-intent" || resource.id.is_some() {
                        return abort_single(
                            services.len(),
                            idx,
                            error(
                                "graph_replay_refused",
                                "Container creation cannot be replayed.",
                            ),
                        );
                    }
                    let span = crate::timings::start(crate::timings::Step::SpecDigest, None);
                    let spec = spec::of(
                        &self.configs[service],
                        &spec::Context {
                            resources: &self.receipt.resources,
                            probe: self.receipt.probes.get(service),
                            managed: self.environments.contains_key(service),
                            relay: self
                                .receipt
                                .relay_startup
                                .as_ref()
                                .and_then(|startup| startup.services.get(service))
                                .map(|selected| selected.bindings.keys().cloned().collect())
                                .unwrap_or_default(),
                            amd64_emulation: resource.amd64_emulation,
                        },
                    );
                    if let Some(span) = span {
                        spec::finish_span(span, &spec, &resource.name);
                    }
                    match spec {
                        Ok(digest) => specs[idx] = Some(digest),
                        Err(err) => return abort_single(services.len(), idx, err),
                    }
                    if let Some(probe) = self.receipt.probes.get(service) {
                        probes::attach(self.configs.get_mut(service).expect("service"), probe);
                    }
                }
                Mode::Restart => {
                    if resource.phase != "start-intent" {
                        return abort_single(
                            services.len(),
                            idx,
                            error("graph_replay_refused", "Restart intent is missing."),
                        );
                    }
                    if resource.id.is_none() {
                        return abort_single(
                            services.len(),
                            idx,
                            error(
                                "graph_replay_refused",
                                "Restart requires a confirmed immutable container ID.",
                            ),
                        );
                    }
                    if let Some(probe) = self.receipt.probes.get(service) {
                        probes::attach(self.configs.get_mut(service).expect("service"), probe);
                    }
                }
                Mode::Resume => {
                    if resource.phase != "start-intent" {
                        return abort_single(
                            services.len(),
                            idx,
                            error("graph_extend", "Selected container is no longer stopped."),
                        );
                    }
                    if resource.id.is_none() {
                        return abort_single(
                            services.len(),
                            idx,
                            error(
                                "graph_resource_identity",
                                "Selected container has no confirmed ID.",
                            ),
                        );
                    }
                }
            }
        }
        // Phase 1a: parallel pre-create/pre-start inspection and fresh probe storage setup.
        let phase1a: Vec<Result<(), CandidateError>> = {
            let engine = &self.engine;
            let receipt = &self.receipt;
            let configs = &self.configs;
            let expected_environment = &self.expected_environment;
            #[cfg(test)]
            let root = &self.root;
            let run_one = |service: &str, mode: Mode| -> Result<(), CandidateError> {
                let resource = &receipt.resources[&format!("container:{service}")];
                match mode {
                    Mode::Fresh => {
                        let inspect = || {
                            if crate::timings::measure_candidate(
                                crate::timings::Step::ContainerInspect,
                                None,
                                |_| inspect_resource(engine, receipt, resource),
                            )?
                            .is_some()
                            {
                                return Err(error(
                                    "graph_resource_exists",
                                    "Fresh graph cannot adopt an existing container.",
                                ));
                            }
                            Ok(())
                        };
                        if receipt
                            .probes
                            .get(service)
                            .is_some_and(|probe| probe.phase == "allocation-intent")
                        {
                            overlap_pair(
                                !engine.is_fixture_active(),
                                inspect,
                                || probes::execute(engine, receipt, service, "create"),
                                || error("graph_probe_storage", "Probe setup worker panicked."),
                            )?;
                            #[cfg(test)]
                            fault_pause(root, &receipt.run, "probe-after-allocation")?;
                        } else {
                            inspect()?;
                        }
                        Ok(())
                    }
                    Mode::Restart => {
                        let inspect = || {
                            let inspected = inspect_resource(engine, receipt, resource)?
                                .ok_or_else(|| {
                                    if receipt.probes.contains_key(service) {
                                        error(
                                            "graph_probe_identity",
                                            "Restart container disappeared.",
                                        )
                                    } else {
                                        error(
                                            "graph_resource_missing",
                                            "Restart resource is missing.",
                                        )
                                    }
                                })?;
                            Self::verify_config(
                                receipt,
                                service,
                                &configs[service],
                                &expected_environment[service],
                                &inspected,
                            )?;
                            if receipt.probes.contains_key(service)
                                && !matches!(observation(&inspected)?, Observation::Exited { .. })
                            {
                                return Err(error(
                                    "graph_probe_running",
                                    "Restart container is not stopped.",
                                ));
                            }
                            Ok(())
                        };
                        if receipt.probes.contains_key(service) {
                            let (_, prior_exec) = overlap_pair(
                                !engine.is_fixture_active(),
                                inspect,
                                || probes::exec(engine, receipt, service),
                                || {
                                    error(
                                        "graph_probe_running",
                                        "Probe exec inspect worker panicked.",
                                    )
                                },
                            )?;
                            if prior_exec.is_some_and(|v| v["Running"] == true) {
                                return Err(error(
                                    "graph_probe_running",
                                    "Prior probe is still running.",
                                ));
                            }
                        } else {
                            inspect()?;
                        }
                        Ok(())
                    }
                    Mode::Resume => {
                        let inspect = || {
                            let inspected = inspect_resource(engine, receipt, resource)?
                                .ok_or_else(|| {
                                    error(
                                        "graph_resource_missing",
                                        "Selected container disappeared.",
                                    )
                                })?;
                            if !matches!(observation(&inspected)?, Observation::Exited { .. }) {
                                return Err(error(
                                    "graph_extend",
                                    "Selected container is no longer stopped.",
                                ));
                            }
                            restart_policy::verify_admitted(resource, &inspected)?;
                            Ok(())
                        };
                        if receipt.probes.contains_key(service) {
                            let (_, prior_exec) = overlap_pair(
                                !engine.is_fixture_active(),
                                inspect,
                                || probes::exec(engine, receipt, service),
                                || {
                                    error(
                                        "graph_probe_running",
                                        "Probe exec inspect worker panicked.",
                                    )
                                },
                            )?;
                            if prior_exec.is_some_and(|v| v["Running"] == true) {
                                return Err(error(
                                    "graph_probe_running",
                                    "Prior probe is still running.",
                                ));
                            }
                        } else {
                            inspect()?;
                        }
                        Ok(())
                    }
                }
            };
            let phase1a_items: Vec<(&str, Mode)> = services
                .iter()
                .copied()
                .zip(modes.iter().copied())
                .collect();
            run_scoped_batch(
                "prestart_check",
                &phase1a_items,
                |err| {
                    Err(error(
                        "graph_state",
                        format!("Container pre-start worker spawn failed: {err}"),
                    ))
                },
                || Err(error("graph_state", "Container pre-start worker panicked.")),
                |&(service, mode)| run_one(service, mode),
            )
        };
        if phase1a.iter().any(Result::is_err) {
            return Ok(phase1a
                .into_iter()
                .map(|outcome| match outcome {
                    Ok(()) => WaveStartOutcome::AbortedBeforeStart,
                    Err(err) => WaveStartOutcome::Failed(err),
                })
                .collect());
        }
        // Phase 1b: reset probe storage for any restarting/resumed probed siblings.
        let reset_probed: Vec<usize> = services
            .iter()
            .zip(&modes)
            .enumerate()
            .filter_map(|(idx, (&service, &mode))| {
                (mode != Mode::Fresh && self.receipt.probes.contains_key(service)).then_some(idx)
            })
            .collect();
        if !reset_probed.is_empty() {
            for &idx in &reset_probed {
                let service = services[idx];
                let generation = match probes::token() {
                    Ok(token) => token,
                    Err(err) => return abort_single(services.len(), idx, err),
                };
                let probe = self.receipt.probes.get_mut(service).expect("probe");
                probe.generation = generation;
                probe.exec_id = None;
                probe.started_ms = 0;
                probe.phase = "allocation-intent".into();
            }
            self.save()?;
            let reset_results: Vec<Result<(), CandidateError>> = {
                let engine = &self.engine;
                let receipt = &self.receipt;
                #[cfg(test)]
                let root = &self.root;
                let reset_one = |service: &str| -> Result<(), CandidateError> {
                    probes::execute(engine, receipt, service, "reset")?;
                    #[cfg(test)]
                    fault_pause(root, &receipt.run, "probe-after-allocation")?;
                    Ok(())
                };
                run_scoped_batch(
                    "probe_reset",
                    &reset_probed,
                    |err| {
                        Err(error(
                            "graph_probe_storage",
                            format!("Probe reset worker spawn failed: {err}"),
                        ))
                    },
                    || Err(error("graph_probe_storage", "Probe reset worker panicked.")),
                    |&idx| reset_one(services[idx]),
                )
            };
            if reset_results.iter().any(Result::is_err) {
                let mut out: Vec<WaveStartOutcome> = (0..services.len())
                    .map(|_| WaveStartOutcome::AbortedBeforeStart)
                    .collect();
                for (&idx, outcome) in reset_probed.iter().zip(reset_results) {
                    if let Err(err) = outcome {
                        out[idx] = WaveStartOutcome::Failed(err);
                    }
                }
                return Ok(out);
            }
        }
        // Phase 1c: stage managed environments (concurrently across siblings when multiple
        // services in the wave carry managed environments), attach relay mounts, then
        // create, inspect, and verify every fresh container concurrently.
        let fresh_indices: Vec<usize> = modes
            .iter()
            .enumerate()
            .filter_map(|(idx, &mode)| (mode == Mode::Fresh).then_some(idx))
            .collect();
        let mut created_ids: Vec<Option<String>> = vec![None; services.len()];
        if !fresh_indices.is_empty() {
            let mut pending_envs = Vec::new();
            for &idx in &fresh_indices {
                let service = services[idx];
                if let Some(pending) = self.environments.remove(service) {
                    let (uid, gid) = match launcher::identity(&self.configs[service]) {
                        Ok(id) => id,
                        Err(err) => return abort_single(services.len(), idx, err),
                    };
                    let key = format!("container:{service}");
                    let resource_name = self.receipt.resources[&key].name.clone();
                    pending_envs.push((
                        idx,
                        service,
                        resource_name,
                        pending.with_identity(uid, gid),
                    ));
                }
            }
            if !pending_envs.is_empty() {
                if !self.receipt.environment_attached {
                    self.receipt.environment_attached = true;
                    crate::timings::measure_candidate(
                        crate::timings::Step::StartWaveRecord,
                        None,
                        |_| self.save(),
                    )?;
                }
                let guest = self.engine.guest();
                let run_id = self.receipt.run.clone();
                #[cfg(test)]
                let root = &self.root;
                type StagedEnvOutcome =
                    Result<(super::environment::EnvironmentLease, String), CandidateError>;
                let use_verified_stage = !self.engine.is_fixture_active();
                let stage_one = |service: &str,
                                 resource_name: String,
                                 pending: super::environment::PendingEnvironment|
                 -> StagedEnvOutcome {
                    crate::timings::measure_candidate(crate::timings::Step::EnvStage, None, |_| {
                        let binding = Some(super::environment_recovery::GraphBinding {
                            run: run_id.clone(),
                            container: resource_name,
                        });
                        if use_verified_stage {
                            let (lease, path) =
                                pending.stage_bound_verified(guest, service, binding)?;
                            #[cfg(test)]
                            fault_pause(root, &run_id, "after-environment-stage")?;
                            Ok((lease, path))
                        } else {
                            let lease = pending.stage_bound(guest, binding)?;
                            #[cfg(test)]
                            fault_pause(root, &run_id, "after-environment-stage")?;
                            let path = lease.verified_path_with_guest(guest, service)?;
                            Ok((lease, path))
                        }
                    })
                };
                let staged_results: Vec<(usize, &str, StagedEnvOutcome)> =
                    if pending_envs.len() <= 1 || self.engine.is_thread_local_fixture() {
                        pending_envs
                            .into_iter()
                            .map(|(idx, service, resource_name, pending)| {
                                (idx, service, stage_one(service, resource_name, pending))
                            })
                            .collect()
                    } else {
                        std::thread::scope(|scope| {
                            let handles: Vec<_> = pending_envs
                                .into_iter()
                                .map(|(idx, service, resource_name, pending)| {
                                    let handle = std::thread::Builder::new()
                                        .name("stage_env_wave".into())
                                        .spawn_scoped(scope, move || {
                                            stage_one(service, resource_name, pending)
                                        });
                                    (idx, service, handle)
                                })
                                .collect();
                            handles
                            .into_iter()
                            .map(|(idx, service, handle)| {
                                let outcome = match handle {
                                    Ok(join) => join.join().unwrap_or_else(|_| {
                                        Err(error(
                                            "graph_state",
                                            "Managed environment staging worker panicked.",
                                        ))
                                    }),
                                    Err(err) => Err(error(
                                        "graph_state",
                                        format!(
                                            "Managed environment staging worker spawn failed: {err}"
                                        ),
                                    )),
                                };
                                (idx, service, outcome)
                            })
                            .collect()
                        })
                    };
                let mut first_err: Option<(usize, CandidateError)> = None;
                for (idx, service, outcome) in staged_results {
                    match outcome {
                        Ok((lease, path)) => {
                            let files = lease.file_mounts();
                            let wraps = lease.wraps_process();
                            // Always retain every staged lease so rollback cleans up all slots
                            // even if a sibling failed concurrently.
                            self.leases.insert(service.into(), lease);
                            if first_err.is_none() {
                                let config = self.configs.get_mut(service).expect("service");
                                if wraps
                                    && let Err(err) = launcher::attach(
                                        config,
                                        &path,
                                        self.launcher.as_deref().expect("prepared launcher"),
                                    )
                                {
                                    first_err = Some((idx, err));
                                }
                                if first_err.is_none()
                                    && let Err(err) = launcher::attach_files(config, &files)
                                {
                                    first_err = Some((idx, err));
                                }
                            }
                        }
                        Err(err) => {
                            if first_err.is_none() {
                                first_err = Some((idx, err));
                            }
                        }
                    }
                }
                if let Some((idx, err)) = first_err {
                    return abort_single(services.len(), idx, err);
                }
            }
            let mut stamped_bodies: Vec<Value> = Vec::with_capacity(fresh_indices.len());
            for &idx in &fresh_indices {
                let service = services[idx];
                if let Some(startup) = &self.receipt.relay_startup {
                    if let Some(selected) = startup.services.get(service) {
                        if let Err(err) = startup::attach(
                            self.engine.guest().socket_layout(),
                            self.configs.get_mut(service).expect("service"),
                            selected,
                            &startup::guest_directory(&self.receipt.run, &selected.generation),
                            &startup::guest_executable(&self.receipt.run),
                        ) {
                            return abort_single(services.len(), idx, err);
                        }
                    }
                }
                stamped_bodies.push(spec::stamped(
                    &self.configs[service],
                    specs[idx].as_ref().expect("fresh spec"),
                ));
            }
            if let Err(err) = self.check_cancelled() {
                return abort_single(services.len(), fresh_indices[0], err);
            }
            let create_results: Vec<(Option<String>, Result<(), CandidateError>)> = {
                let engine = &self.engine;
                let receipt = &self.receipt;
                let configs = &self.configs;
                let expected_environment = &self.expected_environment;
                let specs_ref = &specs;
                #[cfg(test)]
                let root = &self.root;
                let create_one =
                    |idx: usize, body: &Value| -> (Option<String>, Result<(), CandidateError>) {
                        let service = services[idx];
                        let key = format!("container:{service}");
                        let mut resource = receipt.resources[&key].clone();
                        let value = match crate::timings::measure_candidate(
                            crate::timings::Step::ContainerCreate,
                            None,
                            |_| {
                                engine.request(
                                    Method::POST,
                                    &format!("/v1.53/containers/create?name={}", resource.name),
                                    Some(body),
                                )
                            },
                        ) {
                            Ok(value) => value,
                            Err(err) => return (None, Err(err)),
                        };
                        #[cfg(test)]
                        if let Err(err) = fault_pause(root, &receipt.run, "after-create") {
                            return (None, Err(err));
                        }
                        let id = match value["Id"].as_str().filter(|v| hex(v, 64)) {
                            Some(id) => id.to_owned(),
                            None => {
                                return (
                                    None,
                                    Err(error(
                                        "graph_resource_identity",
                                        "Missing created container identity.",
                                    )),
                                );
                            }
                        };
                        resource.id = Some(id.clone());
                        let verified = (|| -> Result<(), CandidateError> {
                            let inspected = inspect_resource(engine, receipt, &resource)?
                                .ok_or_else(|| {
                                    error("graph_resource_missing", "Created container is missing.")
                                })?;
                            spec::verify_label(
                                &inspected,
                                specs_ref[idx].as_ref().expect("fresh spec"),
                            )?;
                            Self::verify_config(
                                receipt,
                                service,
                                &configs[service],
                                &expected_environment[service],
                                &inspected,
                            )?;
                            Ok(())
                        })();
                        (Some(id), verified)
                    };
                let create_items: Vec<(usize, &Value)> = fresh_indices
                    .iter()
                    .copied()
                    .zip(stamped_bodies.iter())
                    .collect();
                run_scoped_batch(
                    "create_containers",
                    &create_items,
                    |err| {
                        (
                            None,
                            Err(error(
                                "graph_state",
                                format!("Container create worker spawn failed: {err}"),
                            )),
                        )
                    },
                    || {
                        (
                            None,
                            Err(error("graph_state", "Container create worker panicked.")),
                        )
                    },
                    |&(idx, body)| create_one(idx, body),
                )
            };
            let any_failed = create_results.iter().any(|(_, res)| res.is_err());
            if any_failed {
                // Record confirmed IDs for any siblings that created before aborting the wave
                // so cleanup always observes exact immutable container identities. Preserve any
                // receipt or one-off journal durability error rather than letting a later save
                // mask it with a pending-file collision.
                let mut any_recorded = false;
                let mut out: Vec<WaveStartOutcome> = (0..services.len())
                    .map(|_| WaveStartOutcome::AbortedBeforeStart)
                    .collect();
                for (&idx, (id, outcome)) in fresh_indices.iter().zip(create_results) {
                    let key = format!("container:{}", services[idx]);
                    if let Some(id) = id {
                        let resource = self.receipt.resources.get_mut(&key).expect("resource");
                        resource.id = Some(id);
                        resource.phase = "created".into();
                        any_recorded = true;
                    }
                    if let Err(err) = outcome {
                        out[idx] = WaveStartOutcome::Failed(err);
                    }
                }
                if any_recorded {
                    self.save()?;
                    for &idx in &fresh_indices {
                        let key = format!("container:{}", services[idx]);
                        if self.receipt.resources[&key].phase == "created" {
                            one_off::record_effect(
                                &self.root,
                                &key,
                                &self.receipt.resources[&key],
                            )?;
                        }
                    }
                }
                return Ok(out);
            }
            for (&idx, (id, _)) in fresh_indices.iter().zip(create_results) {
                created_ids[idx] = id;
            }
        }
        // Wave Commit 2: durably record confirmed fresh container IDs, `start-intent`,
        // and `exec-intent` for every probed sibling in the wave in ONE atomic commit,
        // overlapping host fsync with read-only pre-start environment lease verification
        // when live (checking commit durability first, then rechecking lease deadlines).
        let any_probed = services
            .iter()
            .any(|service| self.receipt.probes.contains_key(*service));
        let leased_fresh: Vec<usize> = fresh_indices
            .iter()
            .copied()
            .filter(|&idx| self.leases.contains_key(services[idx]))
            .collect();
        let mut lease_verified_during_commit = false;
        if !fresh_indices.is_empty() || any_probed {
            for &idx in &fresh_indices {
                let service = services[idx];
                let key = format!("container:{service}");
                let id = created_ids[idx].clone().expect("created container id");
                let resource = self.receipt.resources.get_mut(&key).expect("resource");
                resource.id = Some(id);
                if key.starts_with("container:job-") {
                    resource.phase = "created".into();
                    one_off::record_effect(&self.root, &key, &self.receipt.resources[&key])?;
                }
                self.receipt
                    .resources
                    .get_mut(&key)
                    .expect("resource")
                    .phase = "start-intent".into();
            }
            for &service in services {
                if let Some(probe) = self.receipt.probes.get_mut(service) {
                    probe.phase = "exec-intent".into();
                }
            }
            if !leased_fresh.is_empty() && !self.engine.is_fixture_active() {
                let guest = self.engine.guest();
                let leases = &self.leases;
                let root = &self.root;
                let receipt = &self.receipt;
                let (save_res, verify_outcomes): (
                    Result<(), CandidateError>,
                    Vec<Result<(), CandidateError>>,
                ) = std::thread::scope(|scope| {
                    let verify_handles: Vec<_> = leased_fresh
                        .iter()
                        .map(|&idx| {
                            let service = services[idx];
                            let lease = &leases[service];
                            scope.spawn(move || {
                                lease.verified_path_with_guest(guest, service).map(|_| ())
                            })
                        })
                        .collect();
                    let save_res = state::write(&root.join("state.json"), receipt);
                    let verify_outcomes = verify_handles
                        .into_iter()
                        .map(|handle| {
                            handle.join().unwrap_or_else(|_| {
                                Err(error(
                                    "graph_environment",
                                    "Environment lease verification worker panicked.",
                                ))
                            })
                        })
                        .collect();
                    (save_res, verify_outcomes)
                });
                save_res?;
                for &idx in &fresh_indices {
                    let key = format!("container:{}", services[idx]);
                    one_off::record_effect(&self.root, &key, &self.receipt.resources[&key])?;
                }
                #[cfg(test)]
                self.fault_pause("wave-after-id-commit")?;
                for (&idx, outcome) in leased_fresh.iter().zip(verify_outcomes) {
                    if let Err(err) = outcome {
                        return abort_single(services.len(), idx, err);
                    }
                    if let Err(err) = self.leases[services[idx]].check_deadline() {
                        return abort_single(services.len(), idx, err);
                    }
                }
                lease_verified_during_commit = true;
            } else {
                self.save()?;
                for &idx in &fresh_indices {
                    let key = format!("container:{}", services[idx]);
                    one_off::record_effect(&self.root, &key, &self.receipt.resources[&key])?;
                }
                #[cfg(test)]
                self.fault_pause("wave-after-id-commit")?;
            }
        }
        // Main-thread pre-start checks (lease path when not overlapped above, startup
        // verify once per wave, cancellation, and `startup.before_start` for fresh containers).
        if !lease_verified_during_commit {
            if leased_fresh.len() == 1 || self.engine.is_fixture_active() {
                for idx in leased_fresh {
                    let service = services[idx];
                    let lease = &self.leases[service];
                    if let Err(err) = lease.verified_path_with_guest(self.engine.guest(), service) {
                        return abort_single(services.len(), idx, err);
                    }
                }
            } else if leased_fresh.len() > 1 {
                let guest = self.engine.guest();
                let leases = &self.leases;
                let outcomes: Vec<Result<(), CandidateError>> = std::thread::scope(|scope| {
                    let handles: Vec<_> = leased_fresh
                        .iter()
                        .map(|&idx| {
                            let service = services[idx];
                            let lease = &leases[service];
                            scope.spawn(move || {
                                lease.verified_path_with_guest(guest, service).map(|_| ())
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|handle| {
                            handle.join().unwrap_or_else(|_| {
                                Err(error(
                                    "graph_environment",
                                    "Environment lease verification worker panicked.",
                                ))
                            })
                        })
                        .collect()
                });
                for (idx, outcome) in leased_fresh.into_iter().zip(outcomes) {
                    if let Err(err) = outcome {
                        return abort_single(services.len(), idx, err);
                    }
                }
            }
        }
        if !fresh_indices.is_empty() {
            if let Some(startup) = self.startup.as_mut() {
                if let Err(err) = startup.verify(&self.engine, &mut self.receipt, &self.root) {
                    return abort_single(services.len(), fresh_indices[0], err);
                }
            }
        }
        if let Err(err) = self.check_cancelled() {
            return abort_single(services.len(), 0, err);
        }
        if !fresh_indices.is_empty() {
            if let Some(startup) = self.startup.as_mut() {
                for &idx in &fresh_indices {
                    let service = services[idx];
                    let id = self.receipt.resources[&format!("container:{service}")]
                        .id
                        .as_deref()
                        .expect("confirmed id");
                    if let Err(err) = startup.before_start(&self.engine, service, id) {
                        return abort_single(services.len(), idx, err);
                    }
                }
            }
        }
        // Phase 2a: start all containers in the wave concurrently.
        let container_ids: Vec<String> = services
            .iter()
            .map(|service| {
                self.receipt.resources[&format!("container:{service}")]
                    .id
                    .clone()
                    .expect("confirmed container id")
            })
            .collect();
        let mut start_results: Vec<Result<(), CandidateError>> = {
            let engine = &self.engine;
            let start_one = |id: &str| -> Result<(), CandidateError> {
                crate::timings::measure(crate::timings::Step::ContainerStart, None, |_| {
                    engine.request(Method::POST, &format!("/v1.53/containers/{id}/start"), None)
                })
                .map(|_| ())
            };
            run_scoped_batch(
                "start_containers",
                &container_ids,
                |err| {
                    Err(error(
                        "graph_state",
                        format!("Container start worker spawn failed: {err}"),
                    ))
                },
                || Err(error("graph_state", "Container start worker panicked.")),
                |id| start_one(id),
            )
        };
        if let Some(startup) = self.startup.as_mut() {
            for &idx in &fresh_indices {
                if start_results[idx].is_ok() {
                    let service = services[idx];
                    if let Err(err) = startup.started(
                        &self.engine,
                        &mut self.receipt,
                        &self.root,
                        &self.configs[service],
                        service,
                    ) {
                        start_results[idx] = Err(err);
                    }
                }
            }
        }
        if start_results.iter().any(Result::is_err) {
            return Ok(start_results
                .into_iter()
                .map(|outcome| match outcome {
                    Ok(()) => WaveStartOutcome::Started,
                    Err(err) => WaveStartOutcome::Failed(err),
                })
                .collect());
        }
        // Phase 2b + Wave Commit 3 + Phase 3: create and launch HTTP probe execs concurrently
        // for any probed siblings, coalesced into ONE `starting` commit for the entire wave.
        let probed_indices: Vec<usize> = services
            .iter()
            .enumerate()
            .filter_map(|(idx, &service)| self.receipt.probes.contains_key(service).then_some(idx))
            .collect();
        if !probed_indices.is_empty() {
            let mut exec_requests: Vec<(usize, String, Value)> =
                Vec::with_capacity(probed_indices.len());
            for &idx in &probed_indices {
                let service = services[idx];
                let probe = &self.receipt.probes[service];
                if probe.phase != "exec-intent" || probe.exec_id.is_some() {
                    let mut out: Vec<WaveStartOutcome> = (0..services.len())
                        .map(|_| WaveStartOutcome::Started)
                        .collect();
                    out[idx] = WaveStartOutcome::Failed(error(
                        "graph_probe_replay",
                        "Probe start cannot be replayed.",
                    ));
                    return Ok(out);
                }
                let mut args = vec!["/run/hack-http-probe".to_owned()];
                match probe.launch_arguments() {
                    Ok(launch) => args.extend(launch),
                    Err(err) => {
                        let mut out: Vec<WaveStartOutcome> = (0..services.len())
                            .map(|_| WaveStartOutcome::Started)
                            .collect();
                        out[idx] = WaveStartOutcome::Failed(err);
                        return Ok(out);
                    }
                }
                let body = json!({
                    "AttachStdout": false,
                    "AttachStderr": false,
                    "User": format!("{}:{}", probe.uid, probe.gid),
                    "Cmd": args,
                });
                exec_requests.push((idx, container_ids[idx].clone(), body));
            }
            let exec_created: Vec<Result<String, CandidateError>> = {
                let engine = &self.engine;
                #[cfg(test)]
                let root = &self.root;
                #[cfg(test)]
                let run_id = self.receipt.run.as_str();
                let create_exec = |id: &str, body: &Value| -> Result<String, CandidateError> {
                    let value = engine.request(
                        Method::POST,
                        &format!("/v1.53/containers/{id}/exec"),
                        Some(body),
                    )?;
                    #[cfg(test)]
                    fault_pause(root, run_id, "probe-after-exec-create")?;
                    value["Id"]
                        .as_str()
                        .filter(|v| hex(v, 64))
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            error("graph_probe_identity", "Missing created probe identity.")
                        })
                };
                run_scoped_batch(
                    "probe_exec_create",
                    &exec_requests,
                    |err| {
                        Err(error(
                            "graph_probe_identity",
                            format!("Probe exec create worker spawn failed: {err}"),
                        ))
                    },
                    || {
                        Err(error(
                            "graph_probe_identity",
                            "Probe exec create worker panicked.",
                        ))
                    },
                    |(_, id, body)| create_exec(id, body),
                )
            };
            if exec_created.iter().any(Result::is_err) {
                let mut out: Vec<WaveStartOutcome> = (0..services.len())
                    .map(|_| WaveStartOutcome::Started)
                    .collect();
                for (&(idx, _, _), outcome) in exec_requests.iter().zip(exec_created) {
                    if let Err(err) = outcome {
                        out[idx] = WaveStartOutcome::Failed(err);
                    }
                }
                return Ok(out);
            }
            let exec_ids: Vec<(usize, String)> = exec_requests
                .iter()
                .zip(exec_created)
                .map(|(&(idx, _, _), res)| (idx, res.expect("checked ok")))
                .collect();
            let started_ms = match probes::now() {
                Ok(ms) => ms,
                Err(err) => {
                    let mut out: Vec<WaveStartOutcome> = (0..services.len())
                        .map(|_| WaveStartOutcome::Started)
                        .collect();
                    out[exec_ids[0].0] = WaveStartOutcome::Failed(err);
                    return Ok(out);
                }
            };
            for (idx, exec_id) in &exec_ids {
                let probe = self.receipt.probes.get_mut(services[*idx]).expect("probe");
                probe.exec_id = Some(exec_id.clone());
                probe.started_ms = started_ms;
                probe.phase = "starting".into();
            }
            self.save()?;
            let exec_started: Vec<Result<(), CandidateError>> = {
                let engine = &self.engine;
                #[cfg(test)]
                let root = &self.root;
                #[cfg(test)]
                let run_id = self.receipt.run.as_str();
                let start_exec = |exec_id: &str| -> Result<(), CandidateError> {
                    engine.request(
                        Method::POST,
                        &format!("/v1.53/exec/{exec_id}/start"),
                        Some(&json!({"Detach":true,"Tty":false})),
                    )?;
                    #[cfg(test)]
                    fault_pause(root, run_id, "probe-after-exec-start")?;
                    Ok(())
                };
                run_scoped_batch(
                    "probe_exec_start",
                    &exec_ids,
                    |err| {
                        Err(error(
                            "graph_probe_identity",
                            format!("Probe exec start worker spawn failed: {err}"),
                        ))
                    },
                    || {
                        Err(error(
                            "graph_probe_identity",
                            "Probe exec start worker panicked.",
                        ))
                    },
                    |(_, exec_id)| start_exec(exec_id),
                )
            };
            if exec_started.iter().any(Result::is_err) {
                let mut out: Vec<WaveStartOutcome> = (0..services.len())
                    .map(|_| WaveStartOutcome::Started)
                    .collect();
                for ((idx, _), outcome) in exec_ids.iter().zip(exec_started) {
                    if let Err(err) = outcome {
                        out[*idx] = WaveStartOutcome::Failed(err);
                    }
                }
                return Ok(out);
            }
        }
        #[cfg(test)]
        if !fresh_indices.is_empty() {
            if let Err(err) = self.fault_pause("after-start") {
                let mut out: Vec<WaveStartOutcome> = (0..services.len())
                    .map(|_| WaveStartOutcome::Started)
                    .collect();
                out[fresh_indices[0]] = WaveStartOutcome::Failed(err);
                return Ok(out);
            }
        }
        Ok((0..services.len())
            .map(|_| WaveStartOutcome::Started)
            .collect())
    }
    fn record_start_wave_outcomes(
        &mut self,
        outcomes: &[(&str, execution::WaveRecordOutcome)],
    ) -> Result<(), CandidateError> {
        use execution::WaveRecordOutcome;
        let mut updated_keys = Vec::new();
        for &(service, outcome) in outcomes {
            let key = format!("container:{service}");
            match outcome {
                WaveRecordOutcome::Started => {
                    self.receipt
                        .resources
                        .get_mut(&key)
                        .ok_or_else(|| error("graph_service", "Unknown graph service."))?
                        .phase = "started".into();
                    if let Some(probe) = self.receipt.probes.get_mut(service)
                        && probe.phase == "starting"
                    {
                        probe.phase = "running".into();
                    }
                    updated_keys.push(key);
                }
                WaveRecordOutcome::Uncertain => {
                    self.receipt
                        .resources
                        .get_mut(&key)
                        .ok_or_else(|| error("graph_service", "Unknown graph service."))?
                        .phase = "uncertain".into();
                    updated_keys.push(key);
                }
                WaveRecordOutcome::AbortedBeforeStart => {}
            }
        }
        if !updated_keys.is_empty() {
            self.save()?;
            for key in &updated_keys {
                one_off::record_effect(&self.root, key, &self.receipt.resources[key])?;
            }
        }
        Ok(())
    }
    fn observe_wave(&mut self, services: &[&str]) -> Result<Vec<Observation>, CandidateError> {
        if let Some(startup) = self.startup.as_mut() {
            startup.verify(&self.engine, &mut self.receipt, &self.root)?;
        }
        if services.len() <= 1 {
            return services
                .iter()
                .map(|service| {
                    let (observation, found) = Self::observe_service(
                        &self.engine,
                        &self.receipt,
                        &self.configs,
                        &self.expected_environment,
                        service,
                    )?;
                    match found {
                        Some(found) => {
                            self.probe_findings.insert((*service).into(), found);
                        }
                        None => {
                            self.probe_findings.remove(*service);
                        }
                    }
                    Ok(observation)
                })
                .collect();
        }
        let engine = &self.engine;
        let receipt = &self.receipt;
        let configs = &self.configs;
        let expected_environment = &self.expected_environment;
        let results: Vec<Result<(Observation, Option<crate::ProbeFinding>), CandidateError>> =
            run_scoped_batch(
                "observe_wave",
                services,
                |err| {
                    Err(error(
                        "graph_state",
                        format!("Service observation worker spawn failed: {err}"),
                    ))
                },
                || Err(error("graph_state", "Service observation worker panicked.")),
                |&service| {
                    Self::observe_service(engine, receipt, configs, expected_environment, service)
                },
            );
        let mut observations = Vec::with_capacity(services.len());
        for (&service, outcome) in services.iter().zip(results) {
            let (observation, found) = outcome?;
            match found {
                Some(found) => {
                    self.probe_findings.insert(service.into(), found);
                }
                None => {
                    self.probe_findings.remove(service);
                }
            }
            observations.push(observation);
        }
        Ok(observations)
    }
    fn observe(&mut self, service: &str) -> Result<Observation, CandidateError> {
        if let Some(startup) = self.startup.as_mut() {
            startup.verify(&self.engine, &mut self.receipt, &self.root)?;
        }
        let (observation, found) = Self::observe_service(
            &self.engine,
            &self.receipt,
            &self.configs,
            &self.expected_environment,
            service,
        )?;
        match found {
            Some(found) => {
                self.probe_findings.insert(service.into(), found);
            }
            None => {
                self.probe_findings.remove(service);
            }
        }
        Ok(observation)
    }
}
/// Explicit fresh attempt only. All commands must be non-secret until managed delivery is qualified.
pub fn run(candidate: &Candidate, options: RunOptions<'_>) -> Result<Receipt, CandidateError> {
    let inputs = project::inputs::compile(
        candidate,
        PlanOptions {
            branch: options.project.branch,
            project: options.project.project,
            compose_file: options.project.compose_file,
            profiles: options.project.profiles,
        },
        options.expected_plan,
        options.non_secret_values,
    )?;
    run_inputs(candidate, options, inputs, BTreeMap::new(), None, None)
}
/// Initial graph startup with a retained foreground dependency owner. The caller
/// must keep runtime alive and use its enrolled cleanup, including after failure.
#[cfg(target_os = "macos")]
pub fn run_with_host_dependencies(
    candidate: &Candidate,
    options: RunOptions<'_>,
    runtime: &mut HostRelayRuntime,
    managed: &BTreeMap<String, BTreeMap<String, String>>,
    lifetime: Duration,
) -> Result<Receipt, CandidateError> {
    run_with_host_dependencies_until(
        candidate,
        options,
        runtime,
        managed,
        &ManagedFiles::new(),
        environment_deadline(lifetime)?,
    )
}
/// Initial dependency startup retaining the exact private-ingress expiry deadline.
#[cfg(target_os = "macos")]
pub fn run_with_host_dependencies_until(
    candidate: &Candidate,
    options: RunOptions<'_>,
    runtime: &mut HostRelayRuntime,
    managed: &BTreeMap<String, BTreeMap<String, String>>,
    files: &ManagedFiles,
    deadline: std::time::Instant,
) -> Result<Receipt, CandidateError> {
    startup::Driver::check_cancelled(runtime)?;
    check_environment_deadline(deadline)?;
    let (inputs, environments) = if managed.is_empty() && files.is_empty() {
        (
            project::inputs::compile(
                candidate,
                PlanOptions {
                    branch: options.project.branch,
                    project: options.project.project,
                    compose_file: options.project.compose_file,
                    profiles: options.project.profiles,
                },
                options.expected_plan,
                options.non_secret_values,
            )?,
            BTreeMap::new(),
        )
    } else {
        compile_environment_inputs_until(candidate, &options, managed, files, deadline)?
    };
    check_environment_deadline(deadline)?;
    startup::Driver::check_cancelled(runtime)?;
    run_inputs(
        candidate,
        options,
        inputs,
        environments,
        Some(runtime),
        None,
    )
}
/// Experimental explicit in-memory delivery. No native provider is selected or called.
pub fn run_with_environment(
    candidate: &Candidate,
    options: RunOptions<'_>,
    managed: &BTreeMap<String, BTreeMap<String, String>>,
    lifetime: Duration,
) -> Result<Receipt, CandidateError> {
    let (inputs, environments) =
        compile_environment_inputs(candidate, &options, managed, lifetime)?;
    run_inputs(candidate, options, inputs, environments, None, None)
}
type EnvironmentInputs = (
    project::inputs::ExecutionInputs,
    BTreeMap<String, super::environment::PendingEnvironment>,
);
fn environment_deadline(lifetime: Duration) -> Result<std::time::Instant, CandidateError> {
    if lifetime.is_zero() || lifetime > super::environment::MAX_LIFETIME {
        return Err(error(
            "environment_input",
            "Environment lifetime exceeded its budget.",
        ));
    }
    std::time::Instant::now()
        .checked_add(lifetime)
        .ok_or_else(|| {
            error(
                "environment_expired",
                "Environment delivery deadline expired.",
            )
        })
}
fn check_environment_deadline(deadline: std::time::Instant) -> Result<(), CandidateError> {
    if deadline
        .checked_duration_since(std::time::Instant::now())
        .is_some_and(|left| !left.is_zero() && left <= super::environment::MAX_LIFETIME)
    {
        Ok(())
    } else {
        Err(error(
            "environment_expired",
            "Environment delivery deadline expired or exceeded its budget.",
        ))
    }
}
fn compile_environment_inputs(
    candidate: &Candidate,
    options: &RunOptions<'_>,
    managed: &BTreeMap<String, BTreeMap<String, String>>,
    lifetime: Duration,
) -> Result<EnvironmentInputs, CandidateError> {
    compile_environment_inputs_until(
        candidate,
        options,
        managed,
        &ManagedFiles::new(),
        environment_deadline(lifetime)?,
    )
}
pub(super) fn compile_environment_inputs_until(
    candidate: &Candidate,
    options: &RunOptions<'_>,
    managed: &BTreeMap<String, BTreeMap<String, String>>,
    files: &ManagedFiles,
    deadline: std::time::Instant,
) -> Result<EnvironmentInputs, CandidateError> {
    if !cfg!(feature = "environment-launcher") {
        return Err(error(
            "environment_launcher_disabled",
            "Build with the environment-launcher feature for experimental delivery.",
        ));
    }
    check_environment_deadline(deadline)?;
    let scoped = project::inputs::compile_scoped(
        candidate,
        PlanOptions {
            branch: options.project.branch,
            project: options.project.project,
            compose_file: options.project.compose_file,
            profiles: options.project.profiles,
        },
        options.expected_plan,
        options.non_secret_values,
        managed,
    )?;
    let environments = pending_environments(&scoped, files, deadline)?;
    check_environment_deadline(deadline)?;
    Ok((scoped.executable, environments))
}
/// Prepare one allocation per service with scoped values and/or private file members.
/// File members require an active reviewed service; they never interpolate or replace
/// Compose configuration. Values-only services keep the original launcher contract.
pub(super) fn pending_environments(
    scoped: &project::inputs::ScopedExecutionInputs,
    files: &ManagedFiles,
    deadline: std::time::Instant,
) -> Result<BTreeMap<String, super::environment::PendingEnvironment>, CandidateError> {
    if files.keys().any(|name| {
        !scoped
            .executable
            .review
            .plan
            .services
            .get(name)
            .is_some_and(|service| service.active)
    }) {
        return Err(error(
            "execution_environment_owner",
            "Managed file members require active service ownership.",
        ));
    }
    let empty = BTreeMap::new();
    scoped
        .managed_environment
        .keys()
        .chain(files.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|name| {
            super::environment::PendingEnvironment::until_with_files(
                name,
                scoped.managed_environment.get(name).unwrap_or(&empty),
                files.get(name).map_or(&[], Vec::as_slice),
                deadline,
            )
            .map(|pending| (name.clone(), pending))
        })
        .collect()
}
/// Launcher admission for wrapped services, owner identity for every private service,
/// and private-file target checks against the compiled container mounts.
pub(super) fn validate_private_delivery(
    configs: &BTreeMap<String, Value>,
    environments: &BTreeMap<String, super::environment::PendingEnvironment>,
) -> Result<(), CandidateError> {
    let mut refusals = process_refusals::Collector::default();
    for (name, pending) in environments {
        let config = &configs[name];
        if pending.wraps_process() {
            refusals.check(name, launcher::validate(config));
        } else {
            refusals.check(
                name,
                launcher::identity(config)
                    .map(|_| ())
                    .map_err(|error| process_refusals::Refused {
                        field: crate::error::ProcessField::User,
                        error,
                    }),
            );
        }
    }
    refusals.finish()?;
    for (name, pending) in environments {
        launcher::validate_files(&configs[name], &pending.file_targets())?;
    }
    Ok(())
}

/// Wrapper admission for host-dependency services, before any runtime state is
/// reserved: their release barrier runs the same materialized process.
pub(super) fn validate_dependency_processes(
    configs: &BTreeMap<String, Value>,
    services: &BTreeSet<String>,
) -> Result<(), CandidateError> {
    let mut refusals = process_refusals::Collector::default();
    for name in services {
        if let Some(config) = configs.get(name) {
            refusals.check(name, launcher::validate(config));
        }
    }
    refusals.finish()
}
/// Services whose process the private launcher wraps, and files-only services whose
/// image user must still be materialized for exact file ownership.
pub(super) fn private_services(
    environments: &BTreeMap<String, super::environment::PendingEnvironment>,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let (wrapped, owners): (Vec<_>, Vec<_>) = environments
        .iter()
        .partition(|(_, pending)| pending.wraps_process());
    (
        wrapped.into_iter().map(|(name, _)| name.clone()).collect(),
        owners.into_iter().map(|(name, _)| name.clone()).collect(),
    )
}

fn run_inputs(
    candidate: &Candidate,
    options: RunOptions<'_>,
    inputs: project::inputs::ExecutionInputs,
    environments: BTreeMap<String, super::environment::PendingEnvironment>,
    startup: Option<&mut dyn startup::Driver>,
    normalized_input: Option<NormalizedInputIdentity>,
) -> Result<Receipt, CandidateError> {
    if let Some(driver) = startup.as_ref() {
        driver.validate_inputs(&inputs)?;
    } else if inputs
        .services
        .values()
        .any(|service| !service.extra_hosts.is_empty())
    {
        return Err(dependency_hosts::refused());
    }
    let root = directory(candidate, options.run_id)?;
    if options.timeout.is_zero() || options.timeout > Duration::from_secs(600) {
        return Err(error(
            "graph_budget",
            "Graph timeout is outside the bounded profile.",
        ));
    }
    if options.live_source && !options.non_secret_values.is_empty() {
        return Err(error(
            "graph_live_source",
            "Live source cannot yet bind external execution substitutions.",
        ));
    }
    source::requested_mode(
        &inputs.review.plan,
        options.source_revision,
        options.live_source,
        options.shared_source,
    )?;
    // The Engine retains OwnedGuest's mutation lease through immutable/live source
    // verification and durable consumer publication, serializing sync and admission.
    let admission_deadline = std::time::Instant::now() + options.timeout;
    #[cfg(target_os = "macos")]
    let engine = Engine::connect_until(candidate, admission_deadline, || {
        startup
            .as_ref()
            .is_some_and(|driver| driver.check_cancelled().is_err())
    })?;
    #[cfg(not(target_os = "macos"))]
    let engine = Engine::connect(candidate)?;
    if engine.guest().profile() != super::Profile::Development {
        return Err(error(
            "graph_profile",
            "Graph allocation requires the explicit development VM profile.",
        ));
    }
    let archived = archive::path(candidate, options.run_id)?;
    let consumed = retention::consumed(candidate, options.run_id)?;
    if root.exists()
        || root.is_symlink()
        || archived.exists()
        || archived.is_symlink()
        || consumed.exists()
        || consumed.is_symlink()
    {
        return Err(error(
            "graph_replay_refused",
            "A graph attempt directory already exists; inspect or clean it explicitly.",
        ));
    }
    super::source_job::check_reservations(&engine)?;
    let source = source::prepare_mode(
        candidate,
        &engine,
        &inputs.review.plan,
        options.source_revision,
        options.live_source,
        options.shared_source,
    )?;
    let mut prepared = config::prepare_delivery(
        inputs,
        options.readiness,
        options.run_id,
        engine.guest().incarnation(),
        source.as_ref(),
        config::DeliveryOptions {
            environment: !environments.is_empty(),
            dependency_hosts: startup.is_some(),
            routing_enrolled: options.routing_enrolled,
            loopback_ports: options.loopback_ports,
        },
    )?;
    initializer_cache::validate_selection(
        &options.release_initializer_cache,
        &prepared.cache_initializers,
    )?;
    check_network_intent(&engine, &prepared.resources)?;
    admission::check(candidate, &engine, None, &prepared.configs)?;
    // Resolve inherited process defaults only from the exact verified image,
    // before the private launcher or the dependency release barrier takes
    // ownership of Entrypoint and Cmd.
    let (mut wrapped, mut file_owners) = private_services(&environments);
    let dependency_processes = startup
        .as_ref()
        .map(|driver| driver.process_services())
        .unwrap_or_default();
    for name in &dependency_processes {
        file_owners.remove(name);
        wrapped.insert(name.clone());
    }
    let expected_environment = if environments.is_empty() {
        crate::timings::measure_candidate(crate::timings::Step::ImageInspect, None, |_| {
            verify_images(
                &engine,
                &prepared.resources,
                &mut prepared.configs,
                &wrapped,
                &file_owners,
                Some(&mut prepared.default_health_cadence),
            )
        })?
    } else {
        let (_, expected) = overlap_pair(
            !engine.is_fixture_active(),
            || super::environment::preflight_capacity(engine.guest(), environments.len()),
            || {
                crate::timings::measure_candidate(crate::timings::Step::ImageInspect, None, |_| {
                    verify_images(
                        &engine,
                        &prepared.resources,
                        &mut prepared.configs,
                        &wrapped,
                        &file_owners,
                        Some(&mut prepared.default_health_cadence),
                    )
                })
            },
            || {
                error(
                    "graph_image",
                    "Image inspection worker terminated unexpectedly.",
                )
            },
        )?;
        expected
    };
    validate_private_delivery(&prepared.configs, &environments)?;
    validate_dependency_processes(&prepared.configs, &dependency_processes)?;
    if let Some(driver) = startup.as_ref() {
        driver.check_cancelled()?;
    }
    let create_graph_root = || -> Result<(), CandidateError> {
        state::private_directory(root.parent().expect("graph parent"))?;
        // HACK-2908: bridge slots and host publications are keyed by run id alone,
        // and a native-format run keeps its journal elsewhere. Under this provider
        // lease, an id that already names a native-format run is never reused.
        if root
            .file_name()
            .is_some_and(|run| native_journal_exists(candidate, run))
        {
            return Err(error(
                "graph_run_id",
                "This graph attempt ID already names a native-format run; nothing was created.",
            ));
        }
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .map_err(state::io)
    };
    let (launcher, probe_states) =
        if !environments.is_empty() && !prepared.probes.is_empty() && !engine.is_fixture_active() {
            let (launcher_path, probe_states) = overlap_pair(
                true,
                || launcher::publish(&engine),
                || probes::fresh(&engine, &prepared.configs, prepared.probes),
                || error("graph_probe_storage", "Probe publish worker panicked."),
            )?;
            if let Some(driver) = startup.as_ref() {
                driver.check_cancelled()?;
            }
            create_graph_root()?;
            (Some(launcher_path), probe_states)
        } else {
            let launcher = if environments.is_empty() {
                None
            } else {
                Some(launcher::publish(&engine)?)
            };
            if let Some(driver) = startup.as_ref() {
                driver.check_cancelled()?;
            }
            create_graph_root()?;
            let probe_states = probes::fresh(&engine, &prepared.configs, prepared.probes)?;
            (launcher, probe_states)
        };
    let receipt = Receipt {
        started_from: None,
        extending: BTreeSet::new(),
        sleep_pending: BTreeSet::new(),
        wake_pending: BTreeSet::new(),
        startup_failure: None,
        normalized_input,
        input_plan_id: None,
        relay_startup: None,
        relay_cleanup: None,
        probes: probe_states,
        version: 1,
        run: options.run_id.into(),
        owner: engine.guest().incarnation().into(),
        namespace: prepared.namespace,
        plan_id: prepared.plan_id,
        phase: "preparing".into(),
        environment_attached: false,
        initializer_cache_release: options
            .release_initializer_cache
            .iter()
            .map(|name| (name.clone(), initializer_cache::Record::selected()))
            .collect(),
        source: source.map(|s| s.binding),
        readiness: options.readiness.clone(),
        resources: prepared.resources,
    };
    let mut session = Session {
        startup,
        engine,
        root,
        receipt,
        configs: prepared.configs,
        default_health_cadence: prepared.default_health_cadence,
        expected_environment,
        probe_findings: BTreeMap::new(),
        restarting: false,
        fresh_cache_completion: true,
        cache_initializers: prepared.cache_initializers,
        environments,
        leases: BTreeMap::new(),
        launcher,
        below_goal: Vec::new(),
    };
    session.save()?;
    let result = (|| {
        // Once the graph directory exists, enroll its cleanup owner before
        // observing cancellation. A pending signal must not strand reserved state.
        if let Some(startup) = session.startup.as_mut() {
            startup.prepare(
                &session.engine,
                &mut session.receipt,
                &session.root,
                &mut session.configs,
            )?;
        }
        session.create_resources(false)?;
        let changes = session.engine_changes();
        execution::run_with_wait(
            &prepared.graph,
            &mut session,
            admission_deadline.saturating_duration_since(std::time::Instant::now()),
            |interval| changes.wait(interval),
        )
    })();
    if let Err(failure) = result {
        session.record_after_started(&failure);
        session.retain_failed_receipt()?;
        return Err(failure);
    }
    Ok(session.receipt.clone())
}
/// The compiler pins the first declared service network in NetworkMode. Select
/// that primary attachment, never a network belonging only to another service.
/// The endpoint resolver independently checks membership/address/generation.
fn endpoint_network<'a>(
    receipt: &Receipt,
    container: &Value,
    networks: &'a BTreeMap<String, Option<Value>>,
) -> Result<Option<&'a Value>, CandidateError> {
    let refused = || {
        error(
            "graph_endpoint_identity",
            "Service primary attachment differs from its recorded owned network.",
        )
    };
    let mode = container["HostConfig"]["NetworkMode"]
        .as_str()
        .ok_or_else(refused)?;
    if mode == "none" {
        return Ok(None);
    }
    let mut matching = receipt
        .resources
        .iter()
        .filter(|(_, resource)| resource.kind == Kind::Network && resource.name == mode);
    let (key, resource) = matching.next().ok_or_else(refused)?;
    if matching.next().is_some() {
        return Err(refused());
    }
    let id = resource
        .id
        .as_deref()
        .filter(|id| hex(id, 64))
        .ok_or_else(refused)?;
    let network = networks
        .get(key)
        .and_then(Option::as_ref)
        .ok_or_else(refused)?;
    if network["Id"].as_str() != Some(id)
        || network["Name"].as_str() != Some(mode)
        || container["NetworkSettings"]["Networks"][mode]["NetworkID"].as_str() != Some(id)
    {
        return Err(refused());
    }
    Ok(Some(network))
}

/// Read-only selection for an explicit dead-owner recovery such as `hack down --recover`:
/// the run's receipt phase, the SHA-256 of its exact receipt bytes, what its
/// foreground publication shows (`absent`, `running`, `exited` or `uncertain`) and,
/// for an interrupted same-boot dead-owner recovery, the original receipt digest that
/// resumes it (`live_owner_recovery`).
///
/// It takes no lease, contacts no guest and grants no authority. The digest only lets
/// a caller select the receipt it observed; each recovery command revalidates its own
/// evidence (owner death, endpoints, inventories) against that selection.
#[cfg(target_os = "macos")]
pub fn foreground_owner(candidate: &Candidate, run: &str) -> Result<Value, CandidateError> {
    use sha2::{Digest, Sha256};
    let owner = state::Owner::load(candidate)?;
    let (receipt, root) = load_at(directory(candidate, run)?, run, &owner.token)?;
    let bytes = host_pin_recovery::read_raw(&root.join("state.json"), 1024 * 1024)?;
    let publication = foreground::transport::published_owner(candidate, run)?;
    let running = publication == foreground::transport::PublishedOwner::Running;
    let resumable = if running {
        None
    } else {
        live_owner_cleanup::resumable_selection(
            candidate,
            &root,
            &receipt,
            publication != foreground::transport::PublishedOwner::Absent,
        )?
    };
    // Recovery hints grant no authority. A malformed sidecar must not prevent
    // authenticated cleanup by a live owner, or poison read-only discovery.
    let hint = dead_owner_cleanup::recovery_hint(candidate, &root, &receipt, &owner, publication)
        .and_then(|selected| {
            let complete =
                selected.is_some() && dead_owner_cleanup::current_completion(&root, &receipt)?;
            Ok((selected, complete))
        });
    let (predecessor, predecessor_complete, predecessor_error) = match hint {
        Ok((selected, complete)) => (selected, complete, None),
        Err(error) => (None, false, Some(error.code)),
    };
    // A stopped receipt can precede the intent's completion commit. Only that
    // exact commit lets a caller skip cleanup and resume partial retirement.
    Ok(json!({
        "version": 1,
        "run": receipt.run,
        "owner": receipt.owner,
        "phase": receipt.phase,
        "receipt_sha256": format!("{:x}", crate::Hex(Sha256::digest(&bytes))),
        "foreground": publication.word(),
        "live_owner_recovery": resumable,
        "failed_start_recoverable": !running && live_owner_cleanup::failed_start_recoverable(&root, &receipt),
        // Whether the cross-boot dead-owner recovery admits this receipt as a start
        // lost before ready (HACK-2714), so a caller starts a stopped pool, or names
        // `hack down --recover`, only for a recovery that can use it. It reads the
        // receipt alone: a caller also requires the owner exited (`foreground`).
        // Selection only, like the fields around it.
        "cross_boot_start": dead_owner_cleanup::unconfirmed_start(&receipt),
        // Whether that recovery can prove the dead owner's relay (HACK-2731): the
        // run holds a bridge slot, or its relay startup settled. A run with no
        // published port and an unsettled relay startup is refused
        // (`relay_owner_refused`), so a caller names `hack down --recover` for
        // a live phase only with this. Selection only, like the fields around it.
        "cross_boot_relay": bridges::cleanup::relay_owner_provable(candidate, &owner.token, &receipt),
        // A stop its owner left at `cleanup-intent` inside its enrolled relay
        // cleanup in a boot that has ended, which the cross-boot recovery retires
        // once the pool boots again (HACK-2746). Never a boot whose provider is
        // still alive (HACK-2757). A caller starts a stopped pool or names
        // `hack down --recover` for it. Selection only, like the fields around it.
        "cross_boot_stop": dead_owner_cleanup::interrupted_stop(candidate, &root, &receipt, &owner),
        // A lost-removal repair whose storage barrier has not confirmed (HACK-2719),
        // read from its host marker: only `hack down --recover` on a running pool
        // finishes it, so a down finding the pool stopped starts it (HACK-2731).
        "lost_removal_pending": fs::symlink_metadata(root.join(LOST_REMOVAL_REPAIR)).is_ok(),
        "dead_owner_recovery": predecessor,
        "dead_owner_recovery_complete": predecessor_complete,
        "dead_owner_recovery_error": predecessor_error,
    }))
}

/// Whether `run` belongs to a foreground relay owner, so its cleanup goes to that
/// owner. Read with the provider lease when it is free, as before; while the lease is
/// held (`provider_busy`, for example by a start loop still warming), the receipt is
/// read without it: the owner, which holds the lease, then performs the cleanup, and
/// no second lease is taken.
#[cfg(target_os = "macos")]
pub fn foreground_owned(candidate: &Candidate, run: &str) -> Result<bool, CandidateError> {
    match inspect(candidate, run) {
        Ok(snapshot) => Ok(snapshot.receipt.relay_startup.is_some()),
        Err(error) if error.code == "provider_busy" => {
            let owner = state::Owner::load(candidate)?;
            let (receipt, _) = load_at(directory(candidate, run)?, run, &owner.token)?;
            Ok(receipt.relay_startup.is_some())
        }
        Err(error) => Err(error),
    }
}

/// Read-only recovery inspection; historical ready phase is not a current health assertion.
/// Read-only inspection of one owned graph attempt.
///
/// A run whose active, archived and consumed journals are all exactly absent and
/// whose foreground owner is not published refuses `graph_unreserved` before any
/// guest access. Absence is a point-in-time observation: only a caller that
/// separately proved its own consumer settled may treat it as "never reserved"
/// (for example a foreground start refused before admission). Every other journal
/// state keeps the ordinary receipt validation.
pub fn inspect(candidate: &Candidate, run: &str) -> Result<Snapshot, CandidateError> {
    inspect_with_startup_wait(candidate, run, false)
}

/// Inspect for a startup caller using the existing provider lease budget.
pub fn inspect_with_startup_wait(
    candidate: &Candidate,
    run: &str,
    startup_wait: bool,
) -> Result<Snapshot, CandidateError> {
    // HACK-2908: a native-format run keeps its own journal. Name that
    // plainly, so a caller that holds only a run id (the shared HTTPS owner)
    // knows to ask `graph native inspect` instead of reading this as absent.
    if native_journal_exists(candidate, std::ffi::OsStr::new(run)) {
        return Err(error(
            "graph_native_run",
            "This run is a native-format run; inspect it with graph native inspect.",
        ));
    }
    #[cfg(target_os = "macos")]
    if unreserved(candidate, run)? {
        return Err(error(
            "graph_unreserved",
            "No runtime state was reserved for this graph attempt: no journal exists and no foreground owner is published. Nothing was created, repaired or adopted.",
        ));
    }
    let engine = if startup_wait {
        Engine::connect_cleanup_for_start(candidate)
    } else {
        Engine::connect_cleanup(candidate)
    }?;
    inspect_using(candidate, &engine, run)
}

/// Lock-free current service states for one owned graph attempt.
///
/// For observers that must not contend with an operation holding the provider
/// lease, such as a foreground `up` reporting service exits while `exec` runs.
/// It takes no lease, issues only engine GETs, verifies each recorded container's
/// ownership labels and identity, runs no probes and grants no authority: the
/// result is a point-in-time observation (`running` health is the engine's own).
#[cfg(target_os = "macos")]
pub fn observe(candidate: &Candidate, run: &str) -> Result<Value, CandidateError> {
    let observer = super::engine::Observer::connect(candidate)?;
    let root = directory(candidate, run)?;
    // Every receipt write replaces `state.json` (pending file and rename), so its
    // identity changes with any write that overlaps the container reads.
    let journal_identity = || {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(root.join("state.json"))
            .ok()
            .map(|meta| (meta.dev(), meta.ino(), meta.mtime(), meta.mtime_nsec()))
    };
    let before = journal_identity();
    let (receipt, _) = load_at(root.clone(), run, observer.incarnation())?;
    let containers: Vec<&Resource> = receipt
        .resources
        .values()
        .filter(|resource| resource.kind == Kind::Container)
        .collect();
    let observe_one = |resource: &Resource| -> Result<Value, CandidateError> {
        match resource.id.as_deref() {
            None => Ok(json!({"state":"absent"})),
            Some(id) => match observer.get(&format!("/v1.53/containers/{id}/json")) {
                Ok(value) => {
                    verify_resource_identity(&receipt, resource, &value)?;
                    observed_service_state(resource, &value)
                }
                Err(error) if error.code == "engine_not_found" => Ok(json!({"state":"absent"})),
                Err(error) => Err(error),
            },
        }
    };
    let mut services = serde_json::Map::new();
    for chunk in containers.chunks(crate::project::execution::MAX_WAVE_CONCURRENCY) {
        let outcomes: Vec<Result<Value, CandidateError>> = if chunk.len() == 1 {
            vec![observe_one(chunk[0])]
        } else {
            std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|resource| scope.spawn(|| observe_one(resource)))
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle.join().unwrap_or_else(|_| {
                            Err(error(
                                "graph_output",
                                "Graph observation worker terminated unexpectedly.",
                            ))
                        })
                    })
                    .collect()
            })
        };
        for (resource, outcome) in chunk.iter().zip(outcomes) {
            services.insert(resource.key.clone(), outcome?);
        }
    }
    // Not settled: a targeted start or in-place restart is journaled, or the
    // receipt changed during the reads. Its stopped services are transitional,
    // and exit observers must not draw a verdict from this observation.
    let settled = receipt.extending.is_empty() && before.is_some() && journal_identity() == before;
    Ok(json!({"run":receipt.run,"phase":receipt.phase,"services":services,"settled":settled}))
}

/// One lock-free service state. A pending engine restart is reported as
/// `restarting` only when the receipt admitted a restart policy; it is never a
/// stopped state, so exit observers keep the foreground graph up. Any other
/// state the graph does not model (an unadmitted restart, a paused container)
/// is `unknown`, which is neither running nor stopped.
#[cfg(any(test, target_os = "macos"))]
fn observed_service_state(resource: &Resource, value: &Value) -> Result<Value, CandidateError> {
    match observation(value) {
        Ok(Observation::Restarting) if !restart_policy::admits_restarting(resource) => {
            Ok(json!({"state":"unknown"}))
        }
        Ok(observed) => serde_json::to_value(observed)
            .map_err(|_| error("graph_output", "Cannot encode graph observation.")),
        Err(_) => Ok(json!({"state":"unknown"})),
    }
}

/// Where inspection reads a run: its active directory, or, once a fresh start
/// archived it as removed (HACK-2576), the archive. The project's CLI may still map
/// such a run until it confirms the removal, so the archived receipt must stay
/// readable there; the caller accepts it only in the `removed` phase.
fn inspection_root(candidate: &Candidate, run: &str) -> Result<PathBuf, CandidateError> {
    let active = directory(candidate, run)?;
    if active.exists() || active.is_symlink() {
        return Ok(active);
    }
    let archived = archive::path(candidate, run)?;
    if archived.exists() || archived.is_symlink() {
        return Ok(archived);
    }
    Ok(active)
}

/// A foreground start binds its publication before it creates the journal, so
/// the journal is checked on both sides of the publication check.
#[cfg(target_os = "macos")]
fn unreserved(candidate: &Candidate, run: &str) -> Result<bool, CandidateError> {
    let absent = |path: &std::path::Path| match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Ok(_) => Ok(false),
        Err(error) => Err(state::io(error)),
    };
    let journals_absent = || -> Result<bool, CandidateError> {
        Ok(absent(&directory(candidate, run)?)?
            && absent(&archive::path(candidate, run)?)?
            && absent(&retention::consumed(candidate, run)?)?)
    };
    if !journals_absent()? {
        return Ok(false);
    }
    let publication = foreground::transport::root(candidate, run)?;
    if !(absent(&publication.join("owner.json"))? && absent(&publication.join("control.sock"))?) {
        return Ok(false);
    }
    journals_absent()
}

fn unchanged_normalized_review(
    receipt: &Receipt,
    plan_id: &str,
    normalized: &NormalizedInputIdentity,
) -> bool {
    receipt.input_plan_id.as_deref().unwrap_or(&receipt.plan_id) == plan_id
        && receipt.normalized_input.as_ref() == Some(normalized)
}

/// Read-only proof for an exact normalized review or a compatible shared-source
/// transition before restart cleanup. Image-only unchanged graphs need no source.
/// Admission repeats the compatibility check while holding the provider lease.
pub fn source_compatibility(
    candidate: &Candidate,
    run: &str,
    plan_id: &str,
    plan: &project::PlanData,
    normalized: &NormalizedInputIdentity,
) -> Result<Value, CandidateError> {
    let refused = || {
        error(
            "graph_source_compatibility",
            "Retained graph or reviewed shared source changed; the current graph was not stopped.",
        )
    };
    if candidate
        .plan_with_branch(&plan.source, plan.branch.as_deref())?
        .namespace
        != plan.namespace
    {
        return Err(refused());
    }
    let engine = Engine::connect_cleanup_for_start(candidate)?;
    let (receipt, root) = load(candidate, &engine, run)?;
    #[cfg(target_os = "macos")]
    let source_rebind = source_device_rebind::select(&engine, &receipt, &root)?;
    #[cfg(target_os = "macos")]
    let source_receipt = source_rebind
        .as_ref()
        .map_or(&receipt, |selected| selected.source_receipt());
    #[cfg(not(target_os = "macos"))]
    let source_receipt = &receipt;
    if !hex(plan_id, 64)
        || project::identity(plan)? != plan_id
        || !normalized.matches_plan(plan)
        || receipt.namespace != plan.namespace
        || !matches!(
            receipt.phase.as_str(),
            "ready-observed" | "stopped-data-retained"
        )
        || root.join("state.pending").exists()
        || root.join("state.pending").is_symlink()
    {
        return Err(refused());
    }
    #[cfg(target_os = "macos")]
    let rebinding = source_rebind.is_some();
    #[cfg(not(target_os = "macos"))]
    let rebinding = false;
    if plan_reconcile::applies(&receipt, plan_id, plan, normalized, rebinding) {
        // Compute is recreated from this review; retained data is reattached by
        // verified identity at admission, which repeats this proof under the lease.
        plan_reconcile::prepare(plan, &receipt, normalized)?;
        return Ok(json!({
            "run": receipt.run,
            "owner": receipt.owner,
            "namespace": receipt.namespace,
            "plan": receipt.plan_id,
            "reviewed_plan": plan_id,
            "source_revision": Value::Null,
            "reconcile": true,
        }));
    }
    let cached = plan
        .services
        .values()
        .any(|service| service.active && service.dependency_cache.is_some());
    let revision = source_receipt
        .source
        .as_ref()
        .map(|binding| binding.revision.as_str());
    let needs_source = cached
        || plan.services.values().any(|service| {
            service.active && service.mounts.iter().any(|mount| mount.kind == "bind")
        });
    if needs_source && revision.is_none() {
        return Err(refused());
    }
    if !unchanged_normalized_review(&receipt, plan_id, normalized)
        && !normalized::source_independent_review(&receipt, plan)
    {
        let revision = revision.ok_or_else(refused)?;
        if hostname_change::prepare(&engine, plan, source_receipt, normalized)?.is_none() {
            source::prepare_shared_changed(
                &engine,
                plan,
                source_receipt,
                cached.then_some(revision),
            )?;
        }
    }
    Ok(json!({
        "run": receipt.run,
        "owner": receipt.owner,
        "namespace": receipt.namespace,
        "plan": receipt.plan_id,
        "reviewed_plan": plan_id,
        "source_revision": if cached { revision } else { None },
    }))
}
pub(super) struct VerifiedGraphInspection {
    pub(super) receipt: Receipt,
    pub(super) root: PathBuf,
    journal_incomplete: bool,
    #[cfg(target_os = "macos")]
    interrupted_start_cleanup_incomplete: bool,
    networks: BTreeMap<String, Option<Value>>,
    entries: BTreeMap<String, (Option<Value>, Option<Observation>)>,
    guest_endpoints: BTreeMap<String, endpoints::GuestEndpoint>,
    port_endpoints: BTreeMap<String, endpoints::GuestEndpoint>,
}

/// Fail-closed graph verification shared by full `inspect_using` and lightweight
/// foreground `owner_status`: validates receipt location/archive phase, interrupted-start
/// cleanup journals, every recorded resource's live identity/driver/labels, container
/// probe identity, and eligible services' declared network attachments without forcing
/// snapshot endpoint/diagnostic construction when unused.
#[cfg(any(target_os = "macos", test))]
pub(super) fn verify_graph_using(
    candidate: &Candidate,
    engine: &(impl Inspection + Sync),
    run: &str,
) -> Result<VerifiedGraphInspection, CandidateError> {
    verify_graph_using_inner(candidate, engine, run, false)
}

fn verify_graph_using_inner(
    candidate: &Candidate,
    engine: &(impl Inspection + Sync),
    run: &str,
    build_endpoints: bool,
) -> Result<VerifiedGraphInspection, CandidateError> {
    let (receipt, root) = load_at(inspection_root(candidate, run)?, run, engine.incarnation())?;
    if root.starts_with(candidate.state_root.join("run/graph-archive"))
        && receipt.phase != "removed"
    {
        return Err(error(
            "graph_confirmation_location",
            "An archived graph attempt is inspected only once it is removed.",
        ));
    }
    let journal_incomplete = root.join("state.pending").exists()
        || root.join("state.pending").is_symlink()
        || startup::require_dependency_rebind_complete(&root, &receipt).is_err();
    #[cfg(target_os = "macos")]
    let interrupted_start_cleanup_incomplete = interrupted_start_cleanup::incomplete(&root, run)?;
    type InspectEntry = Result<(Option<Value>, Option<Observation>), CandidateError>;
    let resource_list: Vec<(&String, &Resource)> = receipt.resources.iter().collect();
    #[cfg(test)]
    let fixture_active = crate::provider::engine::fixture::active(candidate);
    #[cfg(not(test))]
    let fixture_active = false;
    let inspect_entry = |resource: &Resource| -> InspectEntry {
        let inspected = inspect_resource(engine, &receipt, resource)?;
        let observed = match &inspected {
            Some(v) if resource.kind == Kind::Container => Some(
                probes::observe_finding_parallel(
                    engine,
                    &receipt,
                    &resource.key,
                    v,
                    !fixture_active,
                )
                .map(|(obs, _)| obs)?,
            ),
            _ => None,
        };
        Ok((inspected, observed))
    };
    let mut raw_results: BTreeMap<&String, InspectEntry> = BTreeMap::new();
    for chunk in resource_list.chunks(crate::project::execution::MAX_WAVE_CONCURRENCY) {
        let outcomes: Vec<InspectEntry> = if chunk.len() == 1 || fixture_active {
            chunk
                .iter()
                .map(|(_, resource)| inspect_entry(resource))
                .collect()
        } else {
            std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|(_, resource)| scope.spawn(|| inspect_entry(resource)))
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle.join().unwrap_or_else(|_| {
                            Err(error(
                                "graph_state",
                                "Graph inspection worker terminated unexpectedly.",
                            ))
                        })
                    })
                    .collect()
            })
        };
        for ((key, _), outcome) in chunk.iter().zip(outcomes) {
            raw_results.insert(*key, outcome);
        }
    }
    let mut networks = BTreeMap::new();
    for (key, _resource) in receipt
        .resources
        .iter()
        .filter(|(_, r)| r.kind == Kind::Network)
    {
        let (inspected, _) = raw_results.remove(key).expect("network inspected")?;
        networks.insert(key.clone(), inspected);
    }
    let mut entries = BTreeMap::new();
    for (key, resource) in &receipt.resources {
        if resource.kind != Kind::Network {
            let outcome = raw_results.remove(key).expect("resource inspected")?;
            entries.insert(key.clone(), outcome);
        }
    }
    let mut guest_endpoints = BTreeMap::new();
    let mut port_endpoints = BTreeMap::new();
    for (key, resource) in &receipt.resources {
        if resource.kind != Kind::Container {
            continue;
        }
        let Some((Some(v), Some(observation))) = entries.get(key) else {
            continue;
        };
        if !journal_incomplete
            && receipt.phase == "ready-observed"
            && resource.id.is_some()
            && *observation
                == (Observation::Running {
                    health: Health::Healthy,
                })
            && let Some(probe) = receipt.probes.get(&resource.key)
            && endpoint_network(&receipt, v, &networks)?.is_some()
        {
            let boot = engine.boot_id()?;
            if build_endpoints {
                guest_endpoints.insert(
                    resource.key.clone(),
                    endpoints::resolve_attached(
                        v,
                        &networks,
                        probe.config.port,
                        &endpoints::EndpointScope {
                            receipt: &receipt,
                            boot,
                            service: &resource.key,
                        },
                    )?,
                );
            } else {
                endpoints::verify_attached(
                    v,
                    &networks,
                    probe.config.port,
                    &receipt,
                    &resource.key,
                )?;
            }
        }
        if !journal_incomplete
            && receipt.phase == "ready-observed"
            && resource.id.is_some()
            && !resource.loopback_ports.is_empty()
            && matches!(
                *observation,
                Observation::Running {
                    health: Health::Healthy | Health::None
                }
            )
            && endpoint_network(&receipt, v, &networks)?.is_some()
        {
            let boot = engine.boot_id()?;
            for port in &resource.loopback_ports {
                if build_endpoints {
                    port_endpoints.insert(
                        port_endpoint_key(&resource.key, port.target),
                        endpoints::resolve_attached(
                            v,
                            &networks,
                            port.target,
                            &endpoints::EndpointScope {
                                receipt: &receipt,
                                boot,
                                service: &resource.key,
                            },
                        )?,
                    );
                } else {
                    endpoints::verify_attached(v, &networks, port.target, &receipt, &resource.key)?;
                }
            }
        }
    }
    Ok(VerifiedGraphInspection {
        receipt,
        root,
        journal_incomplete,
        #[cfg(target_os = "macos")]
        interrupted_start_cleanup_incomplete,
        networks,
        entries,
        guest_endpoints,
        port_endpoints,
    })
}

fn inspect_using(
    candidate: &Candidate,
    engine: &(impl Inspection + Sync),
    run: &str,
) -> Result<Snapshot, CandidateError> {
    let VerifiedGraphInspection {
        receipt,
        root,
        journal_incomplete,
        #[cfg(target_os = "macos")]
        interrupted_start_cleanup_incomplete,
        networks,
        mut entries,
        guest_endpoints,
        port_endpoints,
    } = verify_graph_using_inner(candidate, engine, run, true)?;
    let mut observations = BTreeMap::new();
    for (key, resource) in &receipt.resources {
        let (inspected, container_observation) = if resource.kind == Kind::Network {
            (networks.get(key).expect("network inspected").clone(), None)
        } else {
            entries.remove(key).expect("resource inspected")
        };
        let value = match inspected {
            None => json!({"state":"absent"}),
            Some(_) if resource.kind == Kind::Container => {
                let observation = container_observation.expect("container observation");
                serde_json::to_value(observation)
                    .map_err(|_| error("graph_state", "Cannot encode observation."))?
            }
            Some(_) => json!({"state":"present"}),
        };
        observations.insert(key.clone(), value);
    }
    let storage_references = storage::references(&receipt, journal_incomplete, &observations);
    let pending_cleanup = cleanup_diagnostics::pending(&receipt, &observations, journal_incomplete);
    let failed_after_started = startup_failure::after_started(&root, &receipt);
    let lost_removal_pending = fs::symlink_metadata(root.join(LOST_REMOVAL_REPAIR)).is_ok();
    Ok(Snapshot {
        receipt,
        journal_incomplete,
        pending_cleanup,
        failed_after_started,
        #[cfg(target_os = "macos")]
        interrupted_start_cleanup_incomplete,
        lost_removal_pending,
        observations,
        startup_observed_ports: Vec::new(),
        guest_endpoints,
        port_endpoints,
        storage_references,
    })
}
/// Explicit owned cleanup. Ordinary cleanup preserves named data; removing it requires `remove_data`.
pub fn cleanup(
    candidate: &Candidate,
    run: &str,
    remove_data: bool,
) -> Result<Receipt, CandidateError> {
    let engine = Engine::connect_cleanup(candidate)?;
    let (receipt, root) = load(candidate, &engine, run)?;
    cleanup_enrollment::ordinary_mutation(&root, &receipt)?;
    let receipt = cleanup_owned(candidate, &engine, receipt, &root, remove_data)?;
    explicit_cleanup_done(&root);
    // The cleaned receipt is committed and ordinary cleanup binds no relay effect identity to
    // its environment inventory, so history is compacted under the same lease. A refusal keeps
    // the records for the next cleanup, restore or archive; it never reports this cleanup failed.
    // Relay-enrolled graphs compact in restore instead (see `environment_recovery::compaction`).
    if let Some(containers) = environment::bound_containers(&receipt) {
        environment::compact_history(candidate, &engine, &receipt.run, &containers);
    }
    Ok(receipt)
}

/// Stopped-only data removal for a graph without a foreground owner. The phase
/// is checked under the same mutation lease that restore needs, so a run that
/// was restored or started since the caller's inspection refuses instead of
/// having its compute stopped. A durable cleanup intent or an already removed
/// receipt resumes.
pub fn remove_retained_data(candidate: &Candidate, run: &str) -> Result<Receipt, CandidateError> {
    let engine = Engine::connect_cleanup(candidate)?;
    // HACK-2576: a fresh start may already have archived this removed run (see
    // `archive::make_room`); removing its data again is then complete as it is.
    let active = directory(candidate, run)?;
    if !active.exists() && !active.is_symlink() {
        let (receipt, root) = load_at(
            archive::path(candidate, run)?,
            run,
            engine.guest().incarnation(),
        )?;
        if receipt.phase == "removed"
            && !root.join("state.pending").exists()
            && !root.join("state.pending").is_symlink()
        {
            archive::verify_removed(&engine, &receipt)?;
            return Ok(receipt);
        }
        return Err(not_retained());
    }
    let (receipt, root) = load(candidate, &engine, run)?;
    if receipt.relay_startup.is_some()
        || !["stopped-data-retained", "cleanup-intent", "removed"].contains(&receipt.phase.as_str())
    {
        return Err(not_retained());
    }
    cleanup_enrollment::ordinary_mutation(&root, &receipt)?;
    let receipt = cleanup_owned(candidate, &engine, receipt, &root, true)?;
    explicit_cleanup_done(&root);
    if let Some(containers) = environment::bound_containers(&receipt) {
        environment::compact_history(candidate, &engine, &receipt.run, &containers);
    }
    Ok(receipt)
}

/// `graph clear-failure-after-started`: remove a stopped run's failure-after-started
/// record under the same provider lease `graph cleanup` takes, so it never races a
/// start. See [`startup_failure::clear_stopped`] for what it refuses.
pub fn clear_failure_after_started(
    candidate: &Candidate,
    run: &str,
) -> Result<Value, CandidateError> {
    let engine = Engine::connect_cleanup(candidate)?;
    let (receipt, root) = load(candidate, &engine, run)?;
    let cleared = startup_failure::clear_stopped(&root, &receipt)?;
    Ok(json!({"run": run, "cleared": cleared}))
}

/// After an explicit cleanup (`graph cleanup`, which `hack down` calls) committed:
/// remove the failure-after-started record. The owner's own cleanup after a failure
/// does not call this, so it keeps the record. Diagnostic only: a failed removal
/// never reports the committed cleanup failed.
pub(super) fn explicit_cleanup_done(root: &std::path::Path) {
    let _ = startup_failure::clear_after_started(root);
}

// The caller retains the VM mutation lease through this entire effect and any
// additional relay confirmation. Never reconnect from inside this function.
fn cleanup_owned(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: Receipt,
    root: &std::path::Path,
    remove_data: bool,
) -> Result<Receipt, CandidateError> {
    cleanup_owned_impl(
        candidate,
        engine,
        receipt,
        root,
        remove_data,
        false,
        true,
        false,
        || Ok(()),
    )
}

fn delete_and_confirm_absent(
    engine: &Engine<'_>,
    receipt: &Receipt,
    resource: &Resource,
    target: &str,
) -> Result<(), CandidateError> {
    let kind = resource.kind;
    let deleted = engine.request(
        Method::DELETE,
        &format!(
            "/v1.53/{}/{target}{}",
            kind.collection(),
            if kind == Kind::Container {
                "?v=true"
            } else {
                ""
            }
        ),
        None,
    );
    match deleted {
        Ok(_) => {}
        Err(err) if err.code == "engine_not_found" => {
            // A resource that disappeared between terminal observation/pre-inspect and DELETE
            // is accepted only after the independent post-DELETE inspect below proves absence.
        }
        Err(err) => return Err(err),
    }
    if inspect_resource(engine, receipt, resource)?.is_some() {
        return Err(error(
            "graph_cleanup_uncertain",
            "Removed graph resource remains visible.",
        ));
    }
    Ok(())
}

/// Remove one journaled resource after stop, then independently observe absence.
fn remove_owned_resource(
    engine: &Engine<'_>,
    receipt: &Receipt,
    resource: &Resource,
    fence: impl Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    fence()?;
    let kind = resource.kind;
    if let Some(value) = inspect_resource(engine, receipt, resource)? {
        let target = if kind == Kind::Volume {
            resource.name.as_str()
        } else {
            value["Id"].as_str().expect("verified id")
        };
        fence()?;
        delete_and_confirm_absent(engine, receipt, resource, target)?;
    }
    volume_subpaths::forget_removed(engine, receipt, resource)?;
    Ok(())
}

/// Reuse an immutable 64-hex container ID already observed and ownership-verified
/// during the immediately preceding lease-held `shutdown::stop_owned` pass.
fn verified_container_target(
    resource: &Resource,
    verified_containers: Option<&BTreeMap<String, shutdown::Terminal>>,
) -> Option<String> {
    if resource.kind != Kind::Container {
        return None;
    }
    let key = format!("container:{}", resource.key);
    let terminal = verified_containers?.get(&key)?;
    let recorded_id = resource.id.as_deref()?;
    if recorded_id == terminal.id && hex(&terminal.id, 64) {
        Some(terminal.id.clone())
    } else {
        None
    }
}

fn remove_owned_resources_with(
    resources: &[&Resource],
    verified_containers: Option<&BTreeMap<String, shutdown::Terminal>>,
    fence: &impl Fn() -> Result<(), CandidateError>,
    inspect_target: &(impl Fn(&Resource) -> Result<Option<String>, CandidateError> + Sync),
    delete_and_confirm: &(impl Fn(&Resource, &str) -> Result<(), CandidateError> + Sync),
    forget_removed: &impl Fn(&Resource) -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    for chunk in resources.chunks(execution::MAX_WAVE_CONCURRENCY) {
        let mut resolved: Vec<Option<String>> = chunk
            .iter()
            .map(|&resource| verified_container_target(resource, verified_containers))
            .collect();
        let need_inspect: Vec<usize> = resolved
            .iter()
            .enumerate()
            .filter_map(|(idx, target)| target.is_none().then_some(idx))
            .collect();
        if !need_inspect.is_empty() {
            fence()?;
            let inspected: Vec<Result<Option<String>, CandidateError>> = run_scoped_batch(
                "cleanup_inspect",
                &need_inspect,
                |err| {
                    Err(error(
                        "graph_cleanup_uncertain",
                        format!("Resource inspect worker spawn failed: {err}"),
                    ))
                },
                || {
                    Err(error(
                        "graph_cleanup_uncertain",
                        "Resource inspect worker panicked.",
                    ))
                },
                |&idx| inspect_target(chunk[idx]),
            );
            for (idx, target) in need_inspect.into_iter().zip(inspected) {
                resolved[idx] = target?;
            }
        }
        let to_delete: Vec<(&Resource, String)> = chunk
            .iter()
            .zip(resolved)
            .filter_map(|(&resource, target)| target.map(|target| (resource, target)))
            .collect();
        if !to_delete.is_empty() {
            fence()?;
            let deleted: Vec<Result<(), CandidateError>> = run_scoped_batch(
                "cleanup_remove",
                &to_delete,
                |err| {
                    Err(error(
                        "graph_cleanup_uncertain",
                        format!("Resource removal worker spawn failed: {err}"),
                    ))
                },
                || {
                    Err(error(
                        "graph_cleanup_uncertain",
                        "Resource removal worker panicked.",
                    ))
                },
                |&(resource, ref target)| delete_and_confirm(resource, target),
            );
            for outcome in deleted {
                outcome?;
            }
        }
        // Serial on main thread to avoid concurrent `run/volume-preparation` directory syncs.
        for &resource in chunk {
            forget_removed(resource)?;
        }
    }
    Ok(())
}

/// Remove a batch of same-kind immutable-ID journaled resources (`Container` or
/// `Network`) concurrently (bounded to [`execution::MAX_WAVE_CONCURRENCY`]) and
/// independently observe absence.
///
/// Mutable-name resources (`Kind::Volume`) are never batched here: each volume
/// executes sequentially through [`remove_owned_resource`] so inspection,
/// `DELETE`, and post-delete absence stay at the per-effect boundary.
///
/// Re-checks `fence` before any unverified inspection chunk and again before
/// issuing `DELETE` requests so `fence` does not need to be `Sync`, while
/// preserving exact ownership verification and deterministic error ordering.
fn remove_owned_resources_parallel_verified(
    engine: &Engine<'_>,
    receipt: &Receipt,
    resources: &[&Resource],
    verified_containers: Option<&BTreeMap<String, shutdown::Terminal>>,
    fence: &impl Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    if (resources.len() <= 1 && verified_containers.is_none())
        || resources.iter().any(|r| r.kind == Kind::Volume)
    {
        for &resource in resources {
            remove_owned_resource(engine, receipt, resource, fence)?;
        }
        return Ok(());
    }
    remove_owned_resources_with(
        resources,
        verified_containers,
        fence,
        &|resource| {
            let Some(value) = inspect_resource(engine, receipt, resource)? else {
                return Ok(None);
            };
            let target = value["Id"].as_str().expect("verified id").to_owned();
            Ok(Some(target))
        },
        &|resource, target| delete_and_confirm_absent(engine, receipt, resource, target),
        &|resource| volume_subpaths::forget_removed(engine, receipt, resource),
    )
}

#[cfg(any(test, target_os = "macos"))]
fn remove_owned_resources_parallel(
    engine: &Engine<'_>,
    receipt: &Receipt,
    resources: &[&Resource],
    fence: &impl Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    remove_owned_resources_parallel_verified(engine, receipt, resources, None, fence)
}

/// Run the independent post-resource cleanup branches (`startup`, `probes`,
/// `environment`) concurrently when `parallel` is true and at least two branches
/// have work, preserving deterministic error precedence (`startup` -> `probes` -> `env`).
///
/// `env_fn` runs on the calling thread so callers can pass a `!Sync` fence.
fn run_post_resource_teardown(
    has_startup: bool,
    has_probes: bool,
    has_env: bool,
    parallel: bool,
    startup_fn: impl FnOnce() -> Result<(), CandidateError> + Send,
    probes_fn: impl FnOnce() -> Result<(), CandidateError> + Send,
    env_fn: impl FnOnce() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    let active = usize::from(has_startup) + usize::from(has_probes) + usize::from(has_env);
    if !parallel || active < 2 {
        if has_startup {
            startup_fn()?;
        }
        if has_probes {
            probes_fn()?;
        }
        if has_env {
            env_fn()?;
        }
        return Ok(());
    }
    let (startup_res, probes_res, env_res) = std::thread::scope(|scope| {
        let startup_handle = has_startup.then(|| {
            std::thread::Builder::new()
                .name("teardown_startup".into())
                .spawn_scoped(scope, startup_fn)
        });
        let probes_handle = has_probes.then(|| {
            std::thread::Builder::new()
                .name("teardown_probes".into())
                .spawn_scoped(scope, probes_fn)
        });
        let env_res = if has_env { env_fn() } else { Ok(()) };
        let startup_res = match startup_handle {
            Some(Ok(handle)) => handle.join().unwrap_or_else(|_| {
                Err(error(
                    "graph_startup_cleanup",
                    "Guest startup cleanup worker panicked.",
                ))
            }),
            Some(Err(err)) => Err(error(
                "graph_startup_cleanup",
                format!("Guest startup cleanup worker spawn failed: {err}"),
            )),
            None => Ok(()),
        };
        let probes_res = match probes_handle {
            Some(Ok(handle)) => handle.join().unwrap_or_else(|_| {
                Err(error(
                    "graph_cleanup_uncertain",
                    "Probe cleanup worker panicked.",
                ))
            }),
            Some(Err(err)) => Err(error(
                "graph_cleanup_uncertain",
                format!("Probe cleanup worker spawn failed: {err}"),
            )),
            None => Ok(()),
        };
        (startup_res, probes_res, env_res)
    });
    startup_res?;
    probes_res?;
    env_res?;
    Ok(())
}

/// Run deferred guest bridge teardown (`stop` + `remove` + slot drop) concurrently
/// with container stop when `overlap` is true, preserving deterministic error order
/// (bridge release error first, matching serial order, then container stop error)
/// and unconditionally joining any started bridge worker before returning.
///
/// The calling thread runs `stop_fn` so callers may pass a `!Sync` fence.
fn run_bridge_and_stop_overlap<T>(
    overlap: bool,
    bridge_fn: impl FnOnce() -> Result<(), CandidateError> + Send,
    stop_fn: impl FnOnce() -> Result<T, CandidateError>,
) -> Result<T, CandidateError> {
    run_bridge_and_stop_overlap_with(overlap, None, bridge_fn, stop_fn)
}

fn run_bridge_and_stop_overlap_with<T>(
    overlap: bool,
    inject_spawn_error: Option<&str>,
    bridge_fn: impl FnOnce() -> Result<(), CandidateError> + Send,
    stop_fn: impl FnOnce() -> Result<T, CandidateError>,
) -> Result<T, CandidateError> {
    if !overlap {
        bridge_fn()?;
        return stop_fn();
    }
    let (bridge_res, stop_res) = std::thread::scope(|scope| {
        let handle = match inject_spawn_error {
            Some(msg) => Err(std::io::Error::other(msg)),
            None => std::thread::Builder::new()
                .name("cleanup_bridges".into())
                .spawn_scoped(scope, bridge_fn),
        };
        match handle {
            Ok(handle) => {
                let stop_res = stop_fn();
                let bridge_res = handle.join().unwrap_or_else(|_| {
                    Err(error(
                        "graph_cleanup_uncertain",
                        "Bridge cleanup worker panicked.",
                    ))
                });
                (bridge_res, Some(stop_res))
            }
            Err(err) => (
                Err(error(
                    "graph_cleanup_uncertain",
                    format!("Bridge cleanup worker spawn failed: {err}"),
                )),
                None,
            ),
        }
    });
    bridge_res?;
    match stop_res {
        Some(res) => res,
        None => Err(error(
            "graph_cleanup_uncertain",
            "Bridge cleanup worker did not start.",
        )),
    }
}

/// An explicit recovery rechecks its independent host proof immediately before
/// each destructive graph effect (always per-effect, never chunk-batched).
#[cfg(any(target_os = "macos", test))]
fn cleanup_owned_fenced(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: Receipt,
    root: &std::path::Path,
    remove_data: bool,
    early_intent: bool,
    fence: impl Fn() -> Result<(), CandidateError>,
) -> Result<Receipt, CandidateError> {
    cleanup_owned_impl(
        candidate,
        engine,
        receipt,
        root,
        remove_data,
        early_intent,
        false,
        false,
        fence,
    )
}

/// Cross-boot dead-owner recovery variant where the caller has already proven
/// `old_boot != current_boot`, so any unsettled `sleep_pending` pause from the
/// ended guest boot is fenced by the VM reboot.
#[cfg(target_os = "macos")]
fn cleanup_owned_fenced_cross_boot(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: Receipt,
    root: &std::path::Path,
    remove_data: bool,
    early_intent: bool,
    fence: impl Fn() -> Result<(), CandidateError>,
) -> Result<Receipt, CandidateError> {
    cleanup_owned_impl(
        candidate,
        engine,
        receipt,
        root,
        remove_data,
        early_intent,
        false,
        true,
        fence,
    )
}

#[allow(clippy::too_many_arguments)]
fn cleanup_owned_impl(
    candidate: &Candidate,
    engine: &Engine<'_>,
    mut receipt: Receipt,
    root: &std::path::Path,
    remove_data: bool,
    early_intent: bool,
    parallel_immutable_removal: bool,
    cross_boot: bool,
    fence: impl Fn() -> Result<(), CandidateError>,
) -> Result<Receipt, CandidateError> {
    if root.join("state.pending").exists() || root.join("state.pending").is_symlink() {
        return Err(error(
            "graph_journal_uncertain",
            "Pending graph journal is retained; cleanup is blocked until journal reconciliation.",
        ));
    }
    fence()?;
    if sleep::needs_cleanup_thaw(&receipt) {
        sleep::thaw_for_cleanup(engine, &mut receipt, root, cross_boot, &fence)?;
        fence()?;
    }
    // Absence recovery must commit the graph cleanup intent before changing a
    // selected relay/bridge inventory. A crash can then resume from an exact
    // durable intent even when an early external effect already completed.
    let environment_slots = if early_intent {
        let slots = environment::cleanup_slots(candidate, engine, &receipt)?;
        receipt.set_phase("cleanup-intent");
        state::write(&root.join("state.json"), &receipt)?;
        fence()?;
        slots
    } else {
        Vec::new()
    };
    startup::cleanup_guest(engine, &receipt, false)?;
    fence()?;
    #[cfg(test)]
    fault_pause(root, &receipt.run, "cleanup-before-publisher-stop")?;
    // In normal live-owner cleanup (`parallel_immutable_removal`, no `early_intent`,
    // no pending sleep thaw, not a thread-local fixture), retire host publications
    // and persist durable `stopping` state in `bridges/store.json` strictly before
    // `cleanup-intent` and container stop, then overlap the disjoint guest relay
    // `stop`+`remove` RPCs with `shutdown::stop_owned`. Emit `GraphCleanupBridges`
    // at most once per cleanup (on Phase 2 when deferred, avoiding duplicate spans).
    let overlap_bridge_teardown = parallel_immutable_removal
        && !early_intent
        && !engine.is_thread_local_fixture()
        && receipt.sleep_pending.is_empty();
    let pending_bridges = if overlap_bridge_teardown {
        bridges::begin_release_run(candidate, engine, &receipt)?
    } else {
        crate::timings::measure(crate::timings::Step::GraphCleanupBridges, None, |_| {
            bridges::release_run(candidate, engine, &receipt)
        })?;
        None
    };
    #[cfg(test)]
    if early_intent {
        fault_pause(root, &receipt.run, "absent-after-bridge-release")?;
    }
    let environment_slots = if early_intent {
        environment_slots
    } else {
        let slots = environment::cleanup_slots(candidate, engine, &receipt)?;
        receipt.set_phase("cleanup-intent");
        state::write(&root.join("state.json"), &receipt)?;
        slots
    };
    fence()?;
    if !receipt.sleep_pending.is_empty() {
        sleep::thaw_paused_for_cleanup_retry(engine, &receipt, &fence)?;
        fence()?;
    }
    let stopped_containers = if let Some(pending_bridges) = pending_bridges {
        let bridge_parent = crate::timings::current();
        run_bridge_and_stop_overlap(
            true,
            move || {
                crate::timings::measure(
                    crate::timings::Step::GraphCleanupBridges,
                    bridge_parent,
                    |_| bridges::finish_release_run(candidate, engine, pending_bridges),
                )
            },
            || {
                crate::timings::measure(crate::timings::Step::GraphCleanupStop, None, |_| {
                    shutdown::stop_owned(engine, &mut receipt, root, &fence)
                })
            },
        )?
    } else {
        crate::timings::measure(crate::timings::Step::GraphCleanupStop, None, |_| {
            match shutdown::stop_owned(engine, &mut receipt, root, &fence) {
                Ok(stopped) => Ok(stopped),
                Err(err) => {
                    if !receipt.sleep_pending.is_empty()
                        && sleep::thaw_paused_for_cleanup_retry(engine, &receipt, &fence)?
                    {
                        fence()?;
                        shutdown::stop_owned(engine, &mut receipt, root, &fence)
                    } else {
                        Err(err)
                    }
                }
            }
        })?
    };
    for kind in [Kind::Container, Kind::Network, Kind::Volume] {
        if kind == Kind::Volume && !remove_data {
            // A lost append create reply leaves a volume at create-intent.
            // Settle the retained layout from exact ownership, not the pending
            // receipt: confirmed data stays retained and an absent allocation
            // remains eligible for a later create.
            for key in receipt.resources.keys().cloned().collect::<Vec<_>>() {
                let resource = &receipt.resources[&key];
                if resource.kind == Kind::Volume
                    && matches!(resource.phase.as_str(), "create-intent" | "uncertain")
                {
                    fence()?;
                    let present = inspect_resource(engine, &receipt, resource)?.is_some();
                    receipt.resources.get_mut(&key).expect("resource").phase =
                        if present { "created" } else { "reserved" }.into();
                }
            }
            continue;
        }
        let mut cache_keys = Vec::new();
        let mut removable_keys = Vec::new();
        for (key, resource) in receipt.resources.iter().filter(|(_, r)| r.kind == kind) {
            if resource.cache.is_some() {
                cache_keys.push(key.clone());
            } else {
                removable_keys.push(key.clone());
            }
        }
        if !cache_keys.is_empty() {
            // A graph can release its reference, never destroy a shared cache.
            // Cache-wide collection needs independent references and retention policy.
            if !parallel_immutable_removal || cache_keys.len() <= 1 {
                for key in &cache_keys {
                    fence()?;
                    inspect_resource(engine, &receipt, &receipt.resources[key])?;
                }
            } else {
                for chunk in cache_keys.chunks(execution::MAX_WAVE_CONCURRENCY) {
                    let receipt_ref = &receipt;
                    let inspected: Vec<Result<(), CandidateError>> = run_scoped_batch(
                        "cleanup_cache_inspect",
                        chunk,
                        |err| {
                            Err(error(
                                "graph_cleanup_uncertain",
                                format!("Cache volume inspect worker spawn failed: {err}"),
                            ))
                        },
                        || {
                            Err(error(
                                "graph_cleanup_uncertain",
                                "Cache volume inspect worker panicked.",
                            ))
                        },
                        |key| {
                            let resource = &receipt_ref.resources[key];
                            inspect_resource(engine, receipt_ref, resource).map(|_| ())
                        },
                    );
                    for outcome in inspected {
                        outcome?;
                    }
                }
            }
            for key in &cache_keys {
                receipt.resources.get_mut(key).expect("resource").phase = "released".into();
            }
            state::write(&root.join("state.json"), &receipt)?;
        }
        if !removable_keys.is_empty() {
            let remove_step = match kind {
                Kind::Container => crate::timings::Step::GraphCleanupRemoveContainers,
                Kind::Network => crate::timings::Step::GraphCleanupRemoveNetworks,
                Kind::Volume => crate::timings::Step::GraphCleanupRemoveVolumes,
            };
            let resources: Vec<&Resource> = removable_keys
                .iter()
                .map(|key| &receipt.resources[key])
                .collect();
            crate::timings::measure(remove_step, None, |_| {
                if parallel_immutable_removal && kind != Kind::Volume {
                    let verified_containers = (!engine.is_thread_local_fixture()
                        && kind == Kind::Container)
                        .then_some(&stopped_containers);
                    remove_owned_resources_parallel_verified(
                        engine,
                        &receipt,
                        &resources,
                        verified_containers,
                        &fence,
                    )
                } else {
                    for &resource in &resources {
                        remove_owned_resource(engine, &receipt, resource, &fence)?;
                    }
                    Ok(())
                }
            })?;
            for key in &removable_keys {
                receipt.resources.get_mut(key).expect("resource").phase = "absent".into();
            }
            // The durable cleanup intent owns every retry. Reinspection recovers partial removal;
            // only the final receipt needs another commit, including environment-slot retirement.
            #[cfg(test)]
            fault_pause(root, &receipt.run, "cleanup-after-remove")?;
            #[cfg(test)]
            if kind == Kind::Volume {
                fault_pause(root, &receipt.run, "retained-data-after-volume-remove")?;
            }
        }
    }
    fence()?;
    let has_startup = receipt.relay_startup.is_some();
    let has_probes = !receipt.probes.is_empty();
    let has_env = !environment_slots.is_empty();
    let startup_receipt = has_startup.then(|| receipt.clone());
    let startup_control_only = receipt
        .relay_startup
        .as_ref()
        .is_some_and(|startup| startup.control_only);
    crate::timings::measure(crate::timings::Step::GraphCleanupPost, None, |_| {
        if !parallel_immutable_removal {
            // Explicit fenced recovery rechecks its independent host proof immediately before
            // each destructive post-resource step and before each individual environment slot.
            if has_startup {
                fence()?;
                let startup_receipt = startup_receipt.as_ref().expect("cloned startup receipt");
                startup::cleanup_guest(engine, startup_receipt, true)?;
                if !startup_control_only {
                    startup::verify_cleanup(engine, startup_receipt)?;
                }
            }
            if has_probes {
                fence()?;
                probes::cleanup(engine, &mut receipt)?;
            }
            for slot in &environment_slots {
                fence()?;
                super::environment_recovery::retire(candidate, engine.guest(), slot, None)?;
            }
            Ok(())
        } else {
            run_post_resource_teardown(
                has_startup,
                has_probes,
                has_env,
                !engine.is_thread_local_fixture(),
                || {
                    let startup_receipt = startup_receipt.as_ref().expect("cloned startup receipt");
                    startup::cleanup_guest(engine, startup_receipt, true)?;
                    if !startup_control_only {
                        startup::verify_cleanup(engine, startup_receipt)?;
                    }
                    Ok(())
                },
                || probes::cleanup(engine, &mut receipt),
                || {
                    super::environment_recovery::retire_slots_parallel(
                        candidate,
                        engine.guest(),
                        &environment_slots,
                        &fence,
                    )
                },
            )
        }
    })?;
    fence()?;
    // HACK-2719 / ForegroundLossRecovery.tla durability contract (audited in Wave 1-C):
    // `sync -f /storage` MUST remain here before host `state.json` records `stopped-data-retained`
    // or `removed`. Even on a `cleanup-intent` retry where all resources inspect absent, the prior
    // attempt may have failed before this flush confirmed, so skipping it could resurrect removed
    // containers on a subsequent VM kill.
    crate::timings::measure(
        crate::timings::Step::GraphCleanupStorageBarrier,
        None,
        |_| storage_barrier(engine),
    )?;
    fence()?;
    // Every owned container ID has now been removed and independently verified
    // absent (HTTP 404) and `/storage` has been flushed; any late in-flight
    // `POST /pause` or `POST /unpause` targeting those immutable IDs is
    // permanently rejected by the engine.
    receipt.sleep_pending.clear();
    receipt.wake_pending.clear();
    receipt.set_phase(if remove_data {
        "removed"
    } else {
        "stopped-data-retained"
    });
    state::write(&root.join("state.json"), &receipt)?;
    fence()?;
    #[cfg(target_os = "macos")]
    crate::provider::interactive_session::after_cleanup(candidate, &receipt.run);
    Ok(receipt)
}

/// Flushes the guest's `/storage` filesystem, where the engine keeps its state, and
/// confirms the flush returned. The guest's BusyBox `sync -f` flushes only that
/// filesystem (`syncfs`); a build without that option ignores it and flushes all
/// of them, which is slower but never less durable. The guest script itself first
/// checks the boot, the pool owner and the ext4 `/storage` mount.
const STORAGE_BARRIER: &str = "sync -f /storage\nprintf 'hack-storage-barrier-v1 synced\\n'\n";
const STORAGE_BARRIER_DONE: &str = "hack-storage-barrier-v1 synced\n";
/// The run-directory marker of a lost-removal repair whose barrier has not yet
/// confirmed (`foreground::retained_data::repair_lost_removals`).
pub(super) const LOST_REMOVAL_REPAIR: &str = "lost-removal-repair.json";
/// The barrier's own bound. The cleanup holds the provider lease, so a flush that
/// stalls must end well before another project's start gives up waiting for it.
const STORAGE_BARRIER_TIMEOUT: Duration = Duration::from_secs(10);

/// Durability barrier for a cleanup that has removed guest resources: commit them
/// to the guest disk before any host record says they are gone (HACK-2719). It runs
/// without allocation admission, so memory pressure cannot refuse a `hack down`. A
/// barrier that does not confirm in time leaves the receipt at `cleanup-intent`,
/// which a repeated `hack down` (and every recovery) resumes by reinspection.
pub(super) fn storage_barrier(engine: &Engine<'_>) -> Result<(), CandidateError> {
    let deadline = std::time::Instant::now() + STORAGE_BARRIER_TIMEOUT;
    storage_barrier_outcome(
        engine
            .guest()
            .execute_cleanup_until(STORAGE_BARRIER, &[], deadline),
    )
}

/// Only a barrier that did not confirm is reported as one: the exec's deadline
/// or a lost reply (`agent_protocol_uncertain`), or a guest command that did not
/// complete with exit 0 (`guest_command_failed`). Every other error keeps its
/// own code and message, so a replaced VM (`guest_identity_mismatch`) or a
/// changed runtime (`runtime_changed`) is not reported as a slow flush
/// (HACK-2731).
fn storage_barrier_outcome(result: Result<String, CandidateError>) -> Result<(), CandidateError> {
    match result {
        Ok(output) => storage_barrier_confirmed(&output),
        Err(error) if STORAGE_BARRIER_UNCONFIRMED.contains(&error.code) => {
            Err(storage_barrier_refused())
        }
        Err(error) => Err(error),
    }
}

/// The exec errors of a barrier that did not confirm ([`storage_barrier_outcome`]).
const STORAGE_BARRIER_UNCONFIRMED: [&str; 2] = ["agent_protocol_uncertain", "guest_command_failed"];

fn storage_barrier_refused() -> CandidateError {
    error(
        "graph_cleanup_uncertain",
        "The guest did not confirm within 10 seconds that the removed graph resources reached its disk, so the cleanup is not recorded yet; retained data is kept. Run hack down again.",
    )
}

fn storage_barrier_confirmed(output: &str) -> Result<(), CandidateError> {
    if output == STORAGE_BARRIER_DONE {
        return Ok(());
    }
    Err(storage_barrier_refused())
}

#[cfg(test)]
mod storage_barrier_tests {
    use super::*;

    #[test]
    fn only_the_exact_confirmation_commits_a_cleanup() {
        // Only the storage filesystem is flushed, within its own short bound.
        assert!(STORAGE_BARRIER.starts_with("sync -f /storage\n"));
        assert_eq!(STORAGE_BARRIER_TIMEOUT, Duration::from_secs(10));
        storage_barrier_confirmed(STORAGE_BARRIER_DONE).unwrap();
        for output in [
            "",
            "hack-storage-barrier-v1 synced",
            "hack-storage-barrier-v1 synced\n\n",
            "sync: error\nhack-storage-barrier-v1 synced\n",
        ] {
            let refused = storage_barrier_confirmed(output).unwrap_err();
            assert_eq!(refused.code, "graph_cleanup_uncertain");
            assert!(refused.message.contains("Run hack down again."));
        }
    }

    #[test]
    fn only_an_unconfirmed_barrier_reports_the_barrier_refusal() {
        // A deadline or lost reply, and a guest command that did not exit 0, did
        // not confirm the flush: they report the barrier's own refusal.
        for code in STORAGE_BARRIER_UNCONFIRMED {
            let refused =
                storage_barrier_outcome(Err(CandidateError::new(code, "failed"))).unwrap_err();
            assert_eq!(refused.code, "graph_cleanup_uncertain");
        }
        // A replaced VM or a changed runtime keeps its own code and message.
        let kept_codes = [
            "guest_identity_mismatch",
            "runtime_changed",
            "provider_busy",
        ];
        for code in kept_codes {
            let kept = storage_barrier_outcome(Err(CandidateError::new(code, "kept"))).unwrap_err();
            assert_eq!(kept.code, code);
            assert_eq!(kept.message, "kept");
        }
        storage_barrier_outcome(Ok(STORAGE_BARRIER_DONE.into())).unwrap();
        let unconfirmed = storage_barrier_outcome(Ok(String::new())).unwrap_err();
        assert_eq!(unconfirmed.code, "graph_cleanup_uncertain");
    }
}

/// The compiled `Healthcheck` to compare with a container's, accepting one created before
/// native emitted the fast first check (HACK-2443): a `StartPeriod` or `StartInterval` equal
/// to the injected default is dropped from the comparison when the container has none. A
/// container that has the field must match it, and any other value is compared as compiled.
pub(super) fn startup_compatible(expected: &Value, actual: &Value) -> Value {
    let mut expected = expected.clone();
    if let Some(fields) = expected.as_object_mut() {
        for (key, default) in [
            ("StartPeriod", crate::project::DEFAULT_START_PERIOD_NANOS),
            (
                "StartInterval",
                crate::project::DEFAULT_START_INTERVAL_NANOS,
            ),
        ] {
            let absent = actual
                .get(key)
                .is_none_or(|value| value.is_null() || value == 0);
            if absent && fields.get(key).and_then(Value::as_u64) == Some(default) {
                fields.remove(key);
            }
        }
    }
    expected
}

fn mismatch(expected: &Value, actual: &Value, path: &str) -> Option<String> {
    match expected {
        Value::Object(fields) => fields.iter().find_map(|(k, v)| {
            let path = format!("{path}.{k}");
            match actual.get(k) {
                Some(a) => mismatch(v, a, &path),
                None if v == &Value::Bool(false) || v.as_array().is_some_and(Vec::is_empty) => None,
                None => Some(path),
            }
        }),
        Value::Array(values) if values.is_empty() && actual.is_null() => None,
        Value::Array(values) => match actual.as_array() {
            Some(a) if a.len() == values.len() => values
                .iter()
                .zip(a)
                .enumerate()
                .find_map(|(i, (e, a))| mismatch(e, a, &format!("{path}[{i}]"))),
            _ => Some(path.into()),
        },
        _ if expected == actual => None,
        _ => Some(path.into()),
    }
}
#[cfg(test)]
fn contains_request(expected: &Value, actual: &Value) -> bool {
    mismatch(expected, actual, "request").is_none()
}

/// A receipt phase an explicit restart may start from: ready, or every service started.
/// The receipt an in-place restart commits before any effect: its containers, and
/// so its [`startup_failure::attempt_generation`], are kept.
fn reserve_restart(receipt: &mut Receipt) {
    receipt.set_phase("restarting");
    for resource in receipt
        .resources
        .values_mut()
        .filter(|r| r.kind == Kind::Container)
    {
        resource.phase = "restart-reserved".into();
    }
}
fn restartable(receipt: &Receipt) -> bool {
    matches!(receipt.phase.as_str(), "ready-observed" | STARTED_OBSERVED)
}

/// Explicit restart of a previously ready (or, with `--report-started`, started) graph
/// after all containers have stopped. IDs are
/// retained; no create is issued. Any incomplete prior transition requires inspection/cleanup.
pub fn restart(candidate: &Candidate, options: RunOptions<'_>) -> Result<Receipt, CandidateError> {
    if options.timeout.is_zero() || options.timeout > Duration::from_secs(600) {
        return Err(error("graph_budget", "Invalid graph timeout."));
    }
    let project_path = options.project.project;
    let inputs = project::inputs::compile(
        candidate,
        options.project,
        options.expected_plan,
        options.non_secret_values,
    )?;
    let engine = Engine::connect(candidate)?;
    if engine.guest().profile() != super::Profile::Development {
        return Err(error(
            "graph_profile",
            "Graph allocation requires the explicit development VM profile.",
        ));
    }
    let (mut receipt, root) = load(candidate, &engine, options.run_id)?;
    normalized::require_file_replay(&receipt)?;
    initializer_cache::require_resolved(&receipt)?;
    cleanup_enrollment::ordinary_mutation(&root, &receipt)?;
    environment::require_replay_supported(&receipt)?;
    if root.join("state.pending").exists()
        || root.join("state.pending").is_symlink()
        || !restartable(&receipt)
        || receipt.readiness != *options.readiness
    {
        return Err(error(
            "graph_replay_refused",
            "Only a completely acknowledged ready or started graph with an unchanged plan can explicitly restart.",
        ));
    }
    super::source_job::check_reservations(&engine)?;
    let source = source::prepare_replay(
        &engine,
        &inputs,
        &receipt,
        options.source_revision,
        options.live_source,
        options.shared_source,
        options.non_secret_values,
    )?;
    let mut prepared = config::prepare(
        inputs,
        options.readiness,
        options.run_id,
        engine.guest().incarnation(),
        source.as_ref(),
    )?;
    config::retain_replay_ownership(&mut prepared, &receipt)?;
    if prepared.namespace != receipt.namespace
        || !same_resource_bindings(&prepared.resources, &receipt.resources)
    {
        return Err(error(
            "graph_receipt",
            "Restart resources differ from the reviewed graph.",
        ));
    }
    check_network_intent(&engine, &prepared.resources)?;
    admission::check(candidate, &engine, Some(options.run_id), &prepared.configs)?;
    for resource in receipt.resources.values() {
        volume_subpaths::prepare(&engine, &receipt, resource, &prepared.configs, false)?;
    }
    let expected_environment = verify_images(
        &engine,
        &prepared.resources,
        &mut prepared.configs,
        &BTreeSet::new(),
        &BTreeSet::new(),
        Some(&mut prepared.default_health_cadence),
    )?;
    probes::unchanged(&prepared.configs, &prepared.probes, &receipt)?;
    let restart_resources: Vec<&Resource> = receipt.resources.values().collect();
    let inspected_resources: Vec<Value> =
        if restart_resources.len() <= 1 || engine.is_fixture_active() {
            let mut values = Vec::with_capacity(restart_resources.len());
            for &resource in &restart_resources {
                let value = inspect_resource(&engine, &receipt, resource)?.ok_or_else(|| {
                    error(
                        "graph_resource_missing",
                        "Restart requires every recorded resource.",
                    )
                })?;
                cache_provenance::verify(&engine, &receipt, resource)?;
                values.push(value);
            }
            values
        } else {
            let mut values = Vec::with_capacity(restart_resources.len());
            for chunk in restart_resources.chunks(execution::MAX_WAVE_CONCURRENCY) {
                let outcomes: Vec<Result<Value, CandidateError>> = std::thread::scope(|scope| {
                    let handles: Vec<_> = chunk
                        .iter()
                        .map(|&resource| {
                            let engine = &engine;
                            let receipt = &receipt;
                            scope.spawn(move || {
                                let value = inspect_resource(engine, receipt, resource)?
                                    .ok_or_else(|| {
                                        error(
                                            "graph_resource_missing",
                                            "Restart requires every recorded resource.",
                                        )
                                    })?;
                                cache_provenance::verify(engine, receipt, resource)?;
                                Ok(value)
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|handle| {
                            handle.join().unwrap_or_else(|_| {
                                Err(error(
                                    "graph_resource_missing",
                                    "Restart resource inspect worker panicked.",
                                ))
                            })
                        })
                        .collect()
                });
                for outcome in outcomes {
                    values.push(outcome?);
                }
            }
            values
        };
    for (&resource, value) in restart_resources.iter().zip(inspected_resources) {
        if resource.kind == Kind::Container {
            admission::unchanged(&value, &prepared.configs[&resource.key])?;
            if let Some(cadence) = prepared.default_health_cadence.get(&resource.key)
                && !cadence.data_volumes.is_empty()
            {
                restart_health_cadence(
                    &spec::Context {
                        resources: &receipt.resources,
                        probe: receipt.probes.get(&resource.key),
                        managed: false,
                        relay: receipt
                            .relay_startup
                            .as_ref()
                            .and_then(|startup| startup.services.get(&resource.key))
                            .map(|selected| selected.bindings.keys().cloned().collect())
                            .unwrap_or_default(),
                        amd64_emulation: resource.amd64_emulation,
                    },
                    prepared
                        .configs
                        .get_mut(&resource.key)
                        .expect("compiled service"),
                    cadence.period,
                    &value,
                )?;
            }
        }
        if resource.kind == Kind::Container
            && (resource.phase != "started"
                || resource.id.is_none()
                || !matches!(observation(&value)?, Observation::Exited { .. }))
        {
            return Err(error(
                "graph_restart_running",
                "Restart requires confirmed, stopped containers and acknowledged prior starts.",
            ));
        }
    }
    source::verify_cache_scope(source.as_ref(), project_path)?;
    #[cfg(target_os = "macos")]
    source_device_rebind::verify_cache_scope_origin(candidate, &receipt)?;
    probes::ensure_published(&engine, &receipt.probes)?;
    reserve_restart(&mut receipt);
    let mut session = Session {
        startup: None,
        engine,
        root,
        receipt,
        configs: prepared.configs,
        default_health_cadence: BTreeMap::new(),
        expected_environment,
        probe_findings: BTreeMap::new(),
        restarting: true,
        fresh_cache_completion: false,
        cache_initializers: BTreeMap::new(),
        environments: BTreeMap::new(),
        leases: BTreeMap::new(),
        launcher: None,
        below_goal: Vec::new(),
    };
    // A restart keeps its containers, and with them the attempt generation the
    // record is bound to, so the previous start's record goes before the restarting
    // receipt commits: a crash between the two cannot leave it beside this attempt.
    // A crash after the removal leaves the previous receipt without it (diagnostic
    // only); every check above already passed, so a refused restart keeps it.
    startup_failure::clear_after_started(&session.root)?;
    session.save()?;
    let changes = session.engine_changes();
    if let Err(failure) =
        execution::run_with_wait(&prepared.graph, &mut session, options.timeout, |interval| {
            changes.wait(interval)
        })
    {
        session.record_after_started(&failure);
        session.retain_failed_receipt()?;
        return Err(failure);
    }
    Ok(session.receipt)
}

#[cfg(test)]
mod tests;

/// Reconcile an interrupted journal for cleanup only. The pending bytes never become execution
/// authority: every possible create already had a name in the last committed receipt. The
/// interrupted file is retained, existing resources are verified, and no engine mutation occurs.
pub fn reconcile(candidate: &Candidate, run: &str) -> Result<Receipt, CandidateError> {
    let engine = Engine::connect_cleanup(candidate)?;
    let (receipt, root) = archive::load_reconciliation(candidate, &engine, run)?;
    reconcile_receipt(&engine, receipt, &root)
}

fn reconcile_receipt(
    engine: &Engine<'_>,
    mut receipt: Receipt,
    root: &std::path::Path,
) -> Result<Receipt, CandidateError> {
    let resources: Vec<&Resource> = receipt.resources.values().collect();
    if resources.len() <= 1 || engine.is_fixture_active() {
        for resource in resources {
            inspect_resource(engine, &receipt, resource)?;
        }
    } else {
        for chunk in resources.chunks(execution::MAX_WAVE_CONCURRENCY) {
            let outcomes: Vec<Result<(), CandidateError>> = std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|&resource| {
                        let receipt = &receipt;
                        scope.spawn(move || inspect_resource(engine, receipt, resource).map(|_| ()))
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle.join().unwrap_or_else(|_| {
                            Err(error(
                                "graph_journal_uncertain",
                                "Reconcile resource inspect worker panicked.",
                            ))
                        })
                    })
                    .collect()
            });
            for outcome in outcomes {
                outcome?;
            }
        }
    }
    if let Some(retained) = journal::retain(root)? {
        state::write(&retained.join("committed.json"), &receipt)?;
        // Enrollment already fences ordinary mutations. Preserve committed
        // terminal evidence so explicit confirmation can independently recover.
        if receipt.relay_cleanup.is_none() {
            receipt.set_phase("reconciled-cleanup-only");
            state::write(&root.join("state.json"), &receipt)?;
        }
    }
    if initializer_cache::abort_after_boot_change(&mut receipt, engine.guest().boot_id())? {
        state::write(&root.join("state.json"), &receipt)?;
    }
    Ok(receipt)
}

/// The caller already holds OwnedGuest's mutation lease. Do not acquire an
/// Engine or source writer lock here: graph admission and sync share this lease.
pub(super) fn check_live_source_consumers(
    guest: &super::lifecycle::OwnedGuest<'_>,
    namespace: &str,
    tree_inode: Option<u64>,
    contract: Option<&project::live_source::Contract>,
) -> Result<(), CandidateError> {
    check_live_source_records(
        guest.candidate(),
        guest.incarnation(),
        namespace,
        tree_inode,
        contract,
    )
}

fn check_live_source_records(
    candidate: &Candidate,
    incarnation: &str,
    namespace: &str,
    tree_inode: Option<u64>,
    contract: Option<&project::live_source::Contract>,
) -> Result<(), CandidateError> {
    let parent = candidate.state_root.join("run/graphs");
    if !parent.try_exists().map_err(state::io)? && !parent.is_symlink() {
        return Ok(());
    }
    state::check_private_directory(&parent)?;
    let entries = fs::read_dir(&parent)
        .map_err(state::io)?
        .take(65)
        .collect::<Result<Vec<_>, _>>()
        .map_err(state::io)?;
    if entries.len() > 64 {
        return Err(error(
            "graph_live_source",
            "Graph consumer inventory exceeds its bound.",
        ));
    }
    for entry in entries {
        let run = entry
            .file_name()
            .into_string()
            .map_err(|_| error("graph_live_source", "Invalid graph consumer directory."))?;
        let root = directory(candidate, &run)?;
        let pending = root.join("state.pending");
        if pending.try_exists().map_err(state::io)? || pending.is_symlink() {
            return Err(error(
                "graph_live_source",
                "Uncertain graph journal blocks source mutation.",
            ));
        }
        let (receipt, _) = load_at(root, &run, incarnation)?;
        check_live_consumer(&receipt, namespace, tree_inode, contract)?;
    }
    Ok(())
}

fn check_live_consumer(
    receipt: &Receipt,
    namespace: &str,
    tree_inode: Option<u64>,
    contract: Option<&project::live_source::Contract>,
) -> Result<(), CandidateError> {
    let Some(live) = receipt
        .source
        .as_ref()
        .and_then(|source| source.live.as_ref())
    else {
        return Ok(());
    };
    if live.workspace.namespace != receipt.namespace
        || live.workspace.provider_incarnation != receipt.owner
    {
        return Err(error(
            "graph_live_source",
            "Graph live workspace identity differs.",
        ));
    }
    if receipt.phase == "removed" {
        if receipt
            .resources
            .values()
            .any(|r| r.phase != "absent" && !(r.cache.is_some() && r.phase == "released"))
        {
            return Err(error(
                "graph_live_source",
                "Removed consumer has unretired resources.",
            ));
        }
        return Ok(());
    }
    if live.workspace.namespace == namespace
        && (tree_inode != Some(live.workspace.tree_inode) || contract != Some(&live.contract))
    {
        return Err(error(
            "graph_live_source",
            "Source update lacks the exact retained consumer contract.",
        ));
    }
    Ok(())
}

/// Called while holding the provider mutation lease, before any workload allocation.
pub(super) fn check_reservations(
    candidate: &Candidate,
    engine: &Engine<'_>,
    except: Option<&str>,
) -> Result<(), CandidateError> {
    if except.is_none() {
        archive::make_room(candidate, engine)?;
    }
    let parent = candidate.state_root.join("run/graphs");
    if parent.exists() || parent.is_symlink() {
        state::check_private_directory(&parent)?;
        let entries: Vec<_> = fs::read_dir(&parent)
            .map_err(state::io)?
            .take(65)
            .collect::<Result<_, _>>()
            .map_err(state::io)?;
        if entries.len() > 64 || (entries.len() == 64 && except.is_none()) {
            return Err(error(
                "graph_retention_budget",
                "64 graph attempts that keep data are retained, so no fresh run fits; remove the data of a project you no longer use (`hack down --remove-data` there) and start again.",
            ));
        }
        for entry in entries {
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| error("graph_receipt", "Invalid graph directory name."))?;
            if except == Some(name.as_str()) {
                continue;
            }
            let (other, other_root) = load(candidate, engine, &name)?;
            if other_root.join("state.pending").exists()
                || other_root.join("state.pending").is_symlink()
                || !["removed", "stopped-data-retained"].contains(&other.phase.as_str())
            {
                return Err(error(
                    "graph_capacity_reserved",
                    "Another graph retains an active or uncertain reservation; inspect and clean it before allocating another graph.",
                ));
            }
        }
    }
    Ok(())
}

fn check_cache_capacity(
    engine: &Engine<'_>,
    owner: &str,
    run_dir: &std::path::Path,
) -> Result<(), CandidateError> {
    let listing = engine.request(Method::GET, "/v1.53/volumes", None)?;
    let volumes = match listing.get("Volumes") {
        Some(Value::Array(volumes)) => volumes.as_slice(),
        Some(Value::Null) => &[],
        _ => {
            return Err(error(
                "graph_cache_inventory",
                "Cannot verify cache volume admission inventory.",
            ));
        }
    };
    let mut count = volumes
        .iter()
        .filter(|v| {
            v["Labels"]["io.hack-local.owner"] == owner
                && v["Labels"]["io.hack-local.kind"] == "dependency-cache"
        })
        .count();
    if count < cache_retention::LIMIT {
        return Ok(());
    }
    // HACK-2576: the oldest caches nothing refers to make room (see `cache_retention`).
    let references = cache_retention::references(run_dir)?;
    let (_, offered) = cache_retention::evictable(volumes, owner, &references);
    for name in offered {
        if count < cache_retention::LIMIT {
            break;
        }
        // Without force: the engine refuses (keeps) a volume a container still uses.
        // A volume already gone frees its place too; any other failure is reported.
        match engine.request(Method::DELETE, &format!("/v1.53/volumes/{name}"), None) {
            Ok(_) => count -= 1,
            Err(error) if error.code == "engine_not_found" => count -= 1,
            Err(error) if error.code == "engine_rejected" => {}
            Err(error) => return Err(error),
        }
    }
    if count >= cache_retention::LIMIT {
        return Err(error(
            "graph_cache_capacity",
            "64 dependency cache volumes are kept and each is still referred to by a retained run or in use by a container; remove the data of a project you no longer use (`hack down --remove-data` there) and start again.",
        ));
    }
    Ok(())
}

/// An image is admitted for exactly the platform its service's reviewed policy may run:
/// Linux arm64 for a native or `prefer-native` service, and Linux amd64 for an opted-in
/// service (either policy) only in a pool whose audited boot enabled x86_64 translation. An
/// `amd64` service never runs an arm64 image natively, even a local content ID.
pub(super) fn admitted_architecture(
    engine: &Engine<'_>,
    resource: &Resource,
    image: &Value,
) -> bool {
    admitted_platform(
        image,
        resource.amd64_emulation,
        engine.guest().amd64_emulation(),
    )
}

fn admitted_platform(
    image: &Value,
    policy: Option<crate::project::Amd64Emulation>,
    translation: bool,
) -> bool {
    use crate::project::Amd64Emulation;
    image["Os"] == "linux"
        && match (image["Architecture"].as_str(), policy) {
            (Some("arm64"), None | Some(Amd64Emulation::PreferNative)) => true,
            (Some("amd64"), Some(_)) => translation,
            _ => false,
        }
}

/// Where the guest mounts the host's Rosetta 2 runtime (virtiofs tag `rosetta`; see
/// `guest-translation.sh`). SmolVM 1.35.4 registers `/mnt/rosetta/rosetta` itself with
/// binfmt_misc flags `OCF`, so `F` keeps the translator open across container mount
/// namespaces. The read-only bind below is kept so the path also exists inside every
/// container whose image runs under translation, as it did for 1.34.1's `rosetta-wrapper`,
/// which started the translator from this path at exec time.
const ROSETTA_RUNTIME: &str = "/mnt/rosetta";

/// Bind the guest's Rosetta runtime read-only into an emulated container. Under 1.34.1's
/// `rosetta-wrapper`, every x86_64 process stopped at its first exec without it (status
/// 127). A service that already mounts something there is refused, not merged.
fn mount_rosetta_runtime(config: &mut Value) -> Result<(), CandidateError> {
    let mounts = config["HostConfig"]["Mounts"]
        .as_array_mut()
        .ok_or_else(|| error("graph_image", "Emulated service mounts are malformed."))?;
    let runtime = json!({
        "Type": "bind",
        "Source": ROSETTA_RUNTIME,
        "Target": ROSETTA_RUNTIME,
        "ReadOnly": true,
        "BindOptions": {"Propagation": "rprivate"}
    });
    // A config verified again (a one-off copies the startup template) already carries the
    // runtime's own mount; an authored bind never has this guest source.
    if mounts.contains(&runtime) {
        return Ok(());
    }
    let claimed = |target: &str| target == ROSETTA_RUNTIME || target.starts_with("/mnt/rosetta/");
    if mounts
        .iter()
        .any(|mount| mount["Target"].as_str().is_some_and(claimed))
    {
        return Err(error(
            "graph_rosetta_mount",
            "An emulated linux/amd64 service cannot mount anything at /mnt/rosetta: native binds the Rosetta 2 runtime there.",
        ));
    }
    mounts.push(runtime);
    Ok(())
}

/// Private delivery stages files for a numeric owner. A named Compose or image user is
/// resolved from the pinned image's own account files and written into the create config
/// (`UID` for a bare name, `UID:GID` for `name:group`), so the Engine runs the same identity. An unknown name is left for the
/// numeric check, which refuses it as before.
fn resolve_named_user(
    engine: &Engine<'_>,
    image: &Value,
    configs: &mut BTreeMap<String, Value>,
    key: &str,
) -> Result<(), CandidateError> {
    let config = configs.get_mut(key).expect("compiled service config");
    let selected = [config.get("User"), image["Config"].get("User")]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find(|user| !user.is_empty())
        .map(str::to_owned);
    if let Some(user) = selected.filter(|user| image_user::named(user)) {
        if let Some(numeric) = image_user::resolve(engine, image, &user)? {
            // A bare name keeps Docker's group lookup: only the UID is written, and the
            // Engine resolves the primary and supplementary groups from the image.
            let numeric = if user.contains(':') {
                numeric
            } else {
                numeric.split(':').next().unwrap_or_default().to_owned()
            };
            config["User"] = Value::String(numeric);
        }
    }
    Ok(())
}

/// The code of a start whose service names an image the native VM does not hold.
const IMAGE_NOT_LOADED: &str = "graph_image_not_loaded";

/// The refusal of a pinned image the engine does not have (HACK-3012). The engine's
/// own not-found answer names neither the cause nor the service, and a start that
/// ends on it leaves the user nothing to act on. Every other failure passes unchanged.
fn image_not_loaded(service: &str, failure: CandidateError) -> CandidateError {
    if failure.code != "engine_not_found" {
        return failure;
    }
    error(
        IMAGE_NOT_LOADED,
        "The image of this service is not loaded in the native VM; nothing of the service was created.",
    )
    .with_service(service)
}

fn verify_images(
    engine: &Engine<'_>,
    resources: &BTreeMap<String, Resource>,
    configs: &mut BTreeMap<String, Value>,
    private_services: &BTreeSet<String>,
    file_owners: &BTreeSet<String>,
    mut cadence: Option<&mut BTreeMap<String, config::DefaultHealthCadence>>,
) -> Result<BTreeMap<String, image_environment::Expected>, CandidateError> {
    let services: Vec<String> = configs.keys().cloned().collect();
    let mut unique_images: Vec<(&str, &str)> = Vec::new();
    let mut seen_images: BTreeSet<&str> = BTreeSet::new();
    for service in &services {
        let resource = resources
            .get(&format!("container:{service}"))
            .filter(|resource| resource.kind == Kind::Container)
            .ok_or_else(|| error("graph_image", "Selected service has no container resource."))?;
        let image_id = resource.image.as_deref().expect("image");
        if seen_images.insert(image_id) {
            unique_images.push((image_id, resource.key.as_str()));
        }
    }
    let mut fetched_images: BTreeMap<&str, Value> = BTreeMap::new();
    for chunk in unique_images.chunks(crate::project::execution::MAX_WAVE_CONCURRENCY) {
        let outcomes: Vec<Result<Value, CandidateError>> = if chunk.len() == 1 {
            vec![engine.request(
                Method::GET,
                &format!("/v1.53/images/{}/json", chunk[0].0),
                None,
            )]
        } else {
            std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|&(image_id, _)| {
                        scope.spawn(move || {
                            engine.request(
                                Method::GET,
                                &format!("/v1.53/images/{image_id}/json"),
                                None,
                            )
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle.join().unwrap_or_else(|_| {
                            Err(error(
                                "graph_image",
                                "Image inspection worker terminated unexpectedly.",
                            ))
                        })
                    })
                    .collect()
            })
        };
        for (&(image_id, service_key), outcome) in chunk.iter().zip(outcomes) {
            let image = outcome.map_err(|failure| image_not_loaded(service_key, failure))?;
            fetched_images.insert(image_id, image);
        }
    }
    let mut expected = BTreeMap::new();
    let mut refusals = process_refusals::Collector::default();
    // The selected configs determine which images to inspect. Volume
    // admission still needs the full set of owned and newly enrolled storage.
    for service in services {
        let resource = resources
            .get(&format!("container:{service}"))
            .filter(|resource| resource.kind == Kind::Container)
            .ok_or_else(|| error("graph_image", "Selected service has no container resource."))?;
        let image = &fetched_images[resource.image.as_deref().expect("image")];
        if image["Id"].as_str() != resource.image.as_deref()
            || !admitted_architecture(engine, resource, image)
        {
            return Err(error(
                "graph_image",
                "Pinned image identity, OS or architecture is incompatible.",
            )
            .with_service(&resource.key));
        }
        if image["Architecture"].as_str() == Some("amd64") {
            mount_rosetta_runtime(
                configs
                    .get_mut(&resource.key)
                    .expect("compiled service config"),
            )
            .map_err(|refusal| refusal.with_service(&resource.key))?;
        }
        // Image VOLUME targets are admitted only when covered by exactly one owned
        // named mount; the engine never allocates anonymous storage for a graph.
        image_volumes::admit(
            &image["Config"]["Volumes"],
            &configs[&resource.key],
            resources,
        )?;
        if let Some(cadence) = cadence
            .as_deref_mut()
            .and_then(|map| map.get_mut(&resource.key))
        {
            cadence.data_volumes = config::data_health_volumes(
                &configs[&resource.key],
                resources,
                &image["Config"]["Volumes"],
            );
        }
        if private_services.contains(&resource.key) || file_owners.contains(&resource.key) {
            resolve_named_user(engine, image, configs, &resource.key)?;
        }
        if private_services.contains(&resource.key) {
            refusals.check(
                &resource.key,
                image_process::apply_private(
                    configs
                        .get_mut(&resource.key)
                        .expect("compiled service config"),
                    &image["Config"],
                ),
            );
        } else if file_owners.contains(&resource.key) {
            refusals.check(
                &resource.key,
                image_process::apply_file_owner(
                    configs
                        .get_mut(&resource.key)
                        .expect("compiled service config"),
                    &image["Config"],
                ),
            );
        }
        expected.insert(
            resource.key.clone(),
            image_environment::compose(&image["Config"]["Env"], &configs[&resource.key]["Env"])?,
        );
    }
    // Every wrapped service is checked before the first refusal is reported.
    refusals.finish()?;
    Ok(expected)
}

#[cfg(test)]
mod image_not_loaded_tests {
    use super::*;

    #[test]
    fn a_pinned_image_the_engine_does_not_have_is_named_with_its_service() {
        // The engine's own answer carries a formatted message, which never leaves the runtime.
        let absent = CandidateError::new("engine_not_found", format!("status {}", 404));
        assert!(!absent.message_fixed);
        let refused = image_not_loaded("web-1.api_x", absent);
        assert_eq!(refused.code, IMAGE_NOT_LOADED);
        assert_eq!(
            serde_json::to_value(&refused).unwrap(),
            json!({
                "code": "graph_image_not_loaded",
                "message": "The image of this service is not loaded in the native VM; nothing of the service was created.",
                "message_fixed": true,
                "service": "web-1.api_x"
            })
        );
    }

    #[test]
    fn every_other_engine_failure_passes_unchanged() {
        for code in [
            "engine_rejected",
            "engine_protocol",
            "native_graph_canceled",
        ] {
            let failure = CandidateError::new(code, format!("status {}", 500));
            let passed = image_not_loaded("web", failure);
            assert_eq!(passed.code, code);
            assert_eq!(passed.message, "status 500");
            assert!(passed.service.is_none() && !passed.message_fixed);
        }
    }
}

#[cfg(test)]
mod rosetta_mount_tests {
    use super::*;

    #[test]
    fn emulated_containers_get_the_rosetta_runtime_and_conflicts_refuse() {
        let mut config = json!({"HostConfig":{"Mounts":[
            {"Type":"volume","Source":"data","Target":"/data"}
        ]}});
        mount_rosetta_runtime(&mut config).unwrap();
        let mounts = config["HostConfig"]["Mounts"].as_array().unwrap();
        assert_eq!(mounts.len(), 2);
        assert_eq!(
            mounts[1],
            json!({"Type":"bind","Source":"/mnt/rosetta","Target":"/mnt/rosetta","ReadOnly":true,"BindOptions":{"Propagation":"rprivate"}})
        );
        for target in ["/mnt/rosetta", "/mnt/rosetta/cache"] {
            let mut taken =
                json!({"HostConfig":{"Mounts":[{"Type":"volume","Source":"x","Target":target}]}});
            assert_eq!(
                mount_rosetta_runtime(&mut taken).unwrap_err().code,
                "graph_rosetta_mount"
            );
        }
        // Verifying an already-mounted config again (a one-off template) is a no-op.
        mount_rosetta_runtime(&mut config).unwrap();
        assert_eq!(config["HostConfig"]["Mounts"].as_array().unwrap().len(), 2);
        // A writable or differently sourced mount at the same target still refuses.
        let mut writable = json!({"HostConfig":{"Mounts":[
            {"Type":"bind","Source":"/mnt/rosetta","Target":"/mnt/rosetta","ReadOnly":false,"BindOptions":{"Propagation":"rprivate"}}
        ]}});
        assert_eq!(
            mount_rosetta_runtime(&mut writable).unwrap_err().code,
            "graph_rosetta_mount"
        );
        // A neighbouring path is not a conflict.
        let mut near = json!({"HostConfig":{"Mounts":[{"Type":"volume","Source":"x","Target":"/mnt/rosetta-data"}]}});
        mount_rosetta_runtime(&mut near).unwrap();
        assert!(mount_rosetta_runtime(&mut json!({"HostConfig":{}})).is_err());
    }
}

#[cfg(test)]
mod wave7_perf_tests {
    use super::*;
    use std::sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    fn container_resource(service: &str, id: Option<&str>) -> Resource {
        Resource {
            kind: Kind::Container,
            key: service.into(),
            name: format!("hkg-{}-container-{service}", "a".repeat(32)),
            id: id.map(str::to_owned),
            image: Some(format!("sha256:{}", "b".repeat(64))),
            cache: None,
            cache_provenance: None,
            disposable_caches: Vec::new(),
            outbound: false,
            routing: None,
            loopback_ports: Vec::new(),
            restart_policy: None,
            networks: None,
            phase: "started".into(),
            cleanup_observed_create: false,
            amd64_emulation: None,
        }
    }

    fn network_resource(name: &str, id: Option<&str>) -> Resource {
        Resource {
            kind: Kind::Network,
            key: name.into(),
            name: format!("hkg-{}-network-{name}", "a".repeat(32)),
            id: id.map(str::to_owned),
            image: None,
            cache: None,
            cache_provenance: None,
            disposable_caches: Vec::new(),
            outbound: true,
            routing: None,
            loopback_ports: Vec::new(),
            restart_policy: None,
            networks: None,
            phase: "created".into(),
            cleanup_observed_create: false,
            amd64_emulation: None,
        }
    }

    fn terminal(id: &str) -> shutdown::Terminal {
        shutdown::Terminal {
            id: id.into(),
            exit_code: 0,
            oom_killed: false,
            stop_requested: true,
            kill_timeout_ms: None,
        }
    }

    #[test]
    fn overlap_pair_runs_concurrently_and_preserves_first_error_precedence() {
        let barrier = Arc::new(Barrier::new(2));
        let b1 = Arc::clone(&barrier);
        let b2 = Arc::clone(&barrier);
        let (a, b) = overlap_pair(
            true,
            || {
                b1.wait();
                Ok::<_, CandidateError>(1usize)
            },
            move || {
                b2.wait();
                Ok::<_, CandidateError>(2usize)
            },
            || error("panic", "panic"),
        )
        .unwrap();
        assert_eq!((a, b), (1, 2));

        // When both branches fail concurrently, first error takes precedence.
        let barrier = Arc::new(Barrier::new(2));
        let b1 = Arc::clone(&barrier);
        let b2 = Arc::clone(&barrier);
        let err = overlap_pair(
            true,
            || {
                b1.wait();
                Err::<(), _>(error("first_err", "first"))
            },
            move || {
                b2.wait();
                Err::<(), _>(error("second_err", "second"))
            },
            || error("panic", "panic"),
        )
        .unwrap_err();
        assert_eq!(err.code, "first_err");

        // Serial mode short-circuits second branch when first fails.
        let second_called = AtomicUsize::new(0);
        let err = overlap_pair(
            false,
            || Err::<(), _>(error("first_err", "first")),
            || {
                second_called.fetch_add(1, Ordering::SeqCst);
                Ok::<(), CandidateError>(())
            },
            || error("panic", "panic"),
        )
        .unwrap_err();
        assert_eq!(err.code, "first_err");
        assert_eq!(second_called.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn precheck_storage_batch_overlaps_retained_and_regular_with_retained_error_precedence() {
        let retained = vec!["volume:db-data".into()];
        let regular = vec!["network:default".into()];
        let barrier = Arc::new(Barrier::new(2));
        let prepared = Mutex::new(Vec::new());
        let b1 = Arc::clone(&barrier);
        let b2 = Arc::clone(&barrier);
        precheck_storage_batch(
            &retained,
            &regular,
            true,
            &|| Ok(()),
            &|key| {
                b1.wait();
                assert_eq!(key, "volume:db-data");
                Ok(())
            },
            &mut |key| {
                prepared.lock().unwrap().push(key.to_owned());
                Ok(())
            },
            &|key| {
                b2.wait();
                assert_eq!(key, "network:default");
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(prepared.into_inner().unwrap(), vec!["volume:db-data"]);

        // Retained error takes precedence over regular error observed in the same wave.
        let barrier = Arc::new(Barrier::new(2));
        let b1 = Arc::clone(&barrier);
        let b2 = Arc::clone(&barrier);
        let err = precheck_storage_batch(
            &retained,
            &regular,
            true,
            &|| Ok(()),
            &|_| {
                b1.wait();
                Err(error("graph_data_missing", "retained missing"))
            },
            &mut |_| Ok(()),
            &|_| {
                b2.wait();
                Err(error("graph_resource_exists", "regular exists"))
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "graph_data_missing");

        // Regular error still surfaces after retained checks and prepare succeed.
        let prepared_count = AtomicUsize::new(0);
        let err = precheck_storage_batch(
            &retained,
            &regular,
            true,
            &|| Ok(()),
            &|_| Ok(()),
            &mut |_| {
                prepared_count.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            &|_| Err(error("graph_resource_exists", "regular exists")),
        )
        .unwrap_err();
        assert_eq!(err.code, "graph_resource_exists");
        assert_eq!(prepared_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn remove_owned_resources_skips_pre_delete_inspect_for_verified_containers_and_falls_back() {
        let id_a = "1".repeat(64);
        let id_b = "2".repeat(64);
        let id_c = "3".repeat(64);
        let c_a = container_resource("api", Some(&id_a));
        let c_b = container_resource("web", Some(&id_b));
        let mut verified = BTreeMap::new();
        verified.insert("container:api".into(), terminal(&id_a));
        verified.insert("container:web".into(), terminal(&id_b));

        // Fast path: 0 pre-delete inspects, concurrent deletes verified with Barrier,
        // fence checked before DELETE, and forget_removed called for every container.
        let inspect_calls = AtomicUsize::new(0);
        let fence_calls = AtomicUsize::new(0);
        let delete_barrier = Arc::new(Barrier::new(2));
        let deleted_targets = Mutex::new(Vec::new());
        let forgotten = Mutex::new(Vec::new());
        remove_owned_resources_with(
            &[&c_a, &c_b],
            Some(&verified),
            &|| {
                fence_calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            &|_| {
                inspect_calls.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            },
            &|resource, target| {
                delete_barrier.wait();
                deleted_targets
                    .lock()
                    .unwrap()
                    .push((resource.key.clone(), target.to_owned()));
                Ok(())
            },
            &|resource| {
                forgotten.lock().unwrap().push(resource.key.clone());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(inspect_calls.load(Ordering::SeqCst), 0);
        assert_eq!(fence_calls.load(Ordering::SeqCst), 1);
        let mut deleted = deleted_targets.into_inner().unwrap();
        deleted.sort();
        assert_eq!(
            deleted,
            vec![("api".into(), id_a.clone()), ("web".into(), id_b.clone())]
        );
        assert_eq!(forgotten.into_inner().unwrap(), vec!["api", "web"]);

        // Mixed chunk: verified container skips inspect; mismatched/missing container falls back.
        let c_mismatch = container_resource("db", Some(&id_c));
        verified.insert("container:db".into(), terminal(&"9".repeat(64)));
        let inspected_keys = Mutex::new(Vec::new());
        let deleted_keys = Mutex::new(Vec::new());
        let fence_calls = AtomicUsize::new(0);
        remove_owned_resources_with(
            &[&c_a, &c_mismatch],
            Some(&verified),
            &|| {
                fence_calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            &|resource| {
                inspected_keys.lock().unwrap().push(resource.key.clone());
                Ok(Some(id_c.clone()))
            },
            &|resource, target| {
                deleted_keys
                    .lock()
                    .unwrap()
                    .push((resource.key.clone(), target.to_owned()));
                Ok(())
            },
            &|_| Ok(()),
        )
        .unwrap();
        assert_eq!(inspected_keys.into_inner().unwrap(), vec!["db"]);
        assert_eq!(fence_calls.load(Ordering::SeqCst), 2);
        let mut deleted = deleted_keys.into_inner().unwrap();
        deleted.sort();
        assert_eq!(
            deleted,
            vec![("api".into(), id_a.clone()), ("db".into(), id_c.clone())]
        );

        // Non-container resources never bypass pre-delete inspect even if map is supplied.
        let net = network_resource("default", Some(&id_a));
        assert!(verified_container_target(&net, Some(&verified)).is_none());
    }

    #[test]
    fn post_resource_teardown_overlaps_active_branches_with_deterministic_error_order() {
        let barrier = Arc::new(Barrier::new(3));
        let b1 = Arc::clone(&barrier);
        let b2 = Arc::clone(&barrier);
        let b3 = Arc::clone(&barrier);
        run_post_resource_teardown(
            true,
            true,
            true,
            true,
            move || {
                b1.wait();
                Ok(())
            },
            move || {
                b2.wait();
                Ok(())
            },
            move || {
                b3.wait();
                Ok(())
            },
        )
        .unwrap();

        // Error precedence: startup > probes > env.
        let err = run_post_resource_teardown(
            true,
            true,
            true,
            true,
            || Err(error("startup_err", "startup")),
            || Err(error("probes_err", "probes")),
            || Err(error("env_err", "env")),
        )
        .unwrap_err();
        assert_eq!(err.code, "startup_err");

        let err = run_post_resource_teardown(
            true,
            true,
            true,
            true,
            || Ok(()),
            || Err(error("probes_err", "probes")),
            || Err(error("env_err", "env")),
        )
        .unwrap_err();
        assert_eq!(err.code, "probes_err");

        let err = run_post_resource_teardown(
            true,
            true,
            true,
            true,
            || Ok(()),
            || Ok(()),
            || Err(error("env_err", "env")),
        )
        .unwrap_err();
        assert_eq!(err.code, "env_err");
    }

    #[test]
    fn bridge_and_stop_overlap_runs_concurrently_and_preserves_error_order_and_join() {
        use std::sync::atomic::{AtomicBool, Ordering};

        // 1. Both branches truly overlap when `overlap = true`.
        let barrier = Arc::new(Barrier::new(2));
        let b1 = Arc::clone(&barrier);
        let b2 = Arc::clone(&barrier);
        let value = run_bridge_and_stop_overlap(
            true,
            move || {
                b1.wait();
                Ok(())
            },
            move || {
                b2.wait();
                Ok(42usize)
            },
        )
        .unwrap();
        assert_eq!(value, 42);

        // 2. When both fail, bridge release error wins (matching serial order) and
        //    the bridge worker is guaranteed joined before returning.
        let bridge_finished = Arc::new(AtomicBool::new(false));
        let finished = Arc::clone(&bridge_finished);
        let err = run_bridge_and_stop_overlap(
            true,
            move || {
                std::thread::sleep(Duration::from_millis(20));
                finished.store(true, Ordering::SeqCst);
                Err(error("bridge_err", "bridge"))
            },
            || Err::<usize, _>(error("stop_err", "stop")),
        )
        .unwrap_err();
        assert_eq!(err.code, "bridge_err");
        assert!(bridge_finished.load(Ordering::SeqCst));

        // 3. When bridge succeeds and stop fails, stop error propagates after join.
        let bridge_finished = Arc::new(AtomicBool::new(false));
        let finished = Arc::clone(&bridge_finished);
        let err = run_bridge_and_stop_overlap(
            true,
            move || {
                std::thread::sleep(Duration::from_millis(20));
                finished.store(true, Ordering::SeqCst);
                Ok(())
            },
            || Err::<usize, _>(error("stop_err", "stop")),
        )
        .unwrap_err();
        assert_eq!(err.code, "stop_err");
        assert!(bridge_finished.load(Ordering::SeqCst));

        // 4. Serial mode (`overlap = false`) does not invoke stop_fn if bridge_fn fails.
        let stop_called = AtomicBool::new(false);
        let err = run_bridge_and_stop_overlap(
            false,
            || Err(error("bridge_err", "bridge")),
            || {
                stop_called.store(true, Ordering::SeqCst);
                Ok(1usize)
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "bridge_err");
        assert!(!stop_called.load(Ordering::SeqCst));

        // 5. Spawn failure returns graph_cleanup_uncertain without invoking stop_fn,
        //    leaving durable stopping + cleanup-intent intact for retry.
        let stop_called = AtomicBool::new(false);
        let err = run_bridge_and_stop_overlap_with(
            true,
            Some("EAGAIN"),
            || Ok(()),
            || {
                stop_called.store(true, Ordering::SeqCst);
                Ok(1usize)
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "graph_cleanup_uncertain");
        assert!(err.message.contains("spawn failed"));
        assert!(!stop_called.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod parallel_wave_review_tests {
    use super::*;
    use crate::provider::engine::fixture::with_concurrent_provider;
    use crate::provider::graph::restart_policy::RestartPolicy;
    use crate::provider::http_probe::HttpProbe;
    use crate::provider::{Profile, artifact};
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    /// HACK-3002: the spawn fault a test arms is taken only by a batch that
    /// test's own thread runs. A fault shared by the process was taken by another
    /// test's batch of the same name, and both tests failed.
    #[test]
    fn an_armed_spawn_fault_is_not_taken_by_a_batch_on_another_thread() {
        let batch = || {
            run_scoped_batch(
                "scoped_fault_owner",
                &[0_u8, 1],
                |_| false,
                || false,
                |_| true,
            )
        };
        with_scoped_spawn_failure_at("scoped_fault_owner", 1, || {
            let other = std::thread::spawn(batch).join().unwrap();
            assert_eq!(other, [true, true], "another thread's batch took the fault");
            assert_eq!(batch(), [true, false], "the arming thread's batch takes it");
        });
        assert_eq!(batch(), [true, true], "the fault is cleared after use");
    }

    struct ShortHomeCleanup {
        link: PathBuf,
        target: PathBuf,
    }
    impl Drop for ShortHomeCleanup {
        fn drop(&mut self) {
            if fs::read_link(&self.link).is_ok_and(|t| t == self.target) {
                let _ = fs::remove_file(&self.link);
            }
        }
    }

    struct ModeRestore(PathBuf, u32);
    impl Drop for ModeRestore {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(self.1));
        }
    }

    struct PortableFixture {
        _home: tests::Fixture,
        _alias: ShortHomeCleanup,
        #[cfg(not(target_os = "macos"))]
        _alias_dir: state::LinuxTestAliasDir,
        candidate: Candidate,
        owner: state::Owner,
        run: String,
        root: PathBuf,
    }

    impl PortableFixture {
        fn new() -> Self {
            let home = tests::Fixture::new();
            let candidate = Candidate::discover(&home.0).unwrap();
            #[cfg(not(target_os = "macos"))]
            let alias_dir = state::LinuxTestAliasDir::new();
            #[cfg(not(target_os = "macos"))]
            let mut owner = state::Owner::create_in_alias_dir_for_test(
                &candidate,
                Profile::Development,
                None,
                Default::default(),
                None,
                None,
                &alias_dir,
            )
            .unwrap();
            #[cfg(target_os = "macos")]
            let mut owner = state::Owner::create_with_project_share(
                &candidate,
                Profile::Development,
                None,
                Default::default(),
                None,
                None,
            )
            .unwrap();
            let alias = ShortHomeCleanup {
                link: owner.short_home.clone(),
                target: candidate.state_root.join("run/smolvm/home"),
            };
            owner.phase = "running".into();
            owner.guest_boot_id = Some("a1234567-1234-4123-8123-a12345678901".into());
            owner.save(&candidate).unwrap();
            drop(state::Lock::acquire(&candidate.state_root.join("run/smolvm")).unwrap());
            let run = probes::token().unwrap();
            let root = directory(&candidate, &run).unwrap();
            state::private_directory(&root).unwrap();
            Self {
                _home: home,
                _alias: alias,
                #[cfg(not(target_os = "macos"))]
                _alias_dir: alias_dir,
                candidate,
                owner,
                run,
                root,
            }
        }
    }

    fn version_json() -> Value {
        json!({
            "Version": artifact::ENGINE_VERSION,
            "Os": "linux",
            "Arch": "arm64",
            "ApiVersion": "1.53"
        })
    }

    fn base_receipt(f: &PortableFixture, phase: &str) -> Receipt {
        serde_json::from_value(json!({
            "version": 1,
            "run": f.run,
            "owner": f.owner.token,
            "namespace": "review-ns",
            "plan_id": "b".repeat(64),
            "phase": phase,
            "readiness": {},
            "resources": {}
        }))
        .unwrap()
    }

    fn container_resource(
        run: &str,
        service: &str,
        id: Option<&str>,
        phase: &str,
        restart_policy: Option<RestartPolicy>,
    ) -> Resource {
        Resource {
            routing: None,
            loopback_ports: Vec::new(),
            networks: None,
            outbound: false,
            cache: None,
            cache_provenance: None,
            disposable_caches: Vec::new(),
            restart_policy,
            kind: Kind::Container,
            key: service.into(),
            name: format!("hkg-{}-{service}", &run[..8]),
            id: id.map(str::to_owned),
            cleanup_observed_create: false,
            image: Some(format!("sha256:{}", "c".repeat(64))),
            phase: phase.into(),
            amd64_emulation: None,
        }
    }

    fn volume_resource(run: &str, key: &str, phase: &str) -> Resource {
        Resource {
            routing: None,
            loopback_ports: Vec::new(),
            networks: None,
            outbound: false,
            cache: None,
            cache_provenance: None,
            disposable_caches: Vec::new(),
            restart_policy: None,
            kind: Kind::Volume,
            key: key.into(),
            name: format!("hkg-{}-{key}", &run[..8]),
            id: None,
            cleanup_observed_create: false,
            image: None,
            phase: phase.into(),
            amd64_emulation: None,
        }
    }

    fn inspected_container(
        receipt: &Receipt,
        resource: &Resource,
        id: &str,
        status: &str,
        running: bool,
        paused: bool,
        restart_name: &str,
    ) -> Value {
        let labels = expected_labels(receipt, resource);
        json!({
            "Id": id,
            "Name": format!("/{}", resource.name),
            "Image": resource.image,
            "Config": {
                "Image": resource.image,
                "Labels": labels,
                "Env": [],
                "StopTimeout": 10,
                "StopSignal": "SIGTERM"
            },
            "HostConfig": {
                "RestartPolicy": { "Name": restart_name, "MaximumRetryCount": 0 }
            },
            "State": {
                "Status": status,
                "Running": running,
                "Paused": paused,
                "Restarting": false,
                "Dead": false,
                "OOMKilled": false,
                "Pid": if running { 42 } else { 0 },
                "ExitCode": 0
            }
        })
    }

    #[test]
    fn a_scheduled_trim_yields_to_an_image_build_a_start_and_a_stopped_pool() {
        use crate::provider::engine::fixture::StorageObserver;
        use crate::provider::lifecycle::{
            cancel_memory_return_for_start, make_due, trim_scheduled,
        };
        for case in ["build", "start", "stopped"] {
            let f = PortableFixture::new();
            let observer = StorageObserver::new(&f.candidate);
            let free_kib = Arc::new(AtomicUsize::new(1024 * 1024));
            let guest_free = Arc::clone(&free_kib);
            with_concurrent_provider(
                &f.candidate,
                move |method, path, _| match (&method, path) {
                    (&Method::GET, "/version") => Ok(version_json()),
                    (&Method::DELETE, _) => {
                        free_kib.fetch_add(512 * 1024, Ordering::SeqCst);
                        Ok(Value::Null)
                    }
                    _ => panic!("unexpected engine request {method} {path}"),
                },
                move |script, _, _| {
                    assert!(script.starts_with("df "), "the pool must not be trimmed");
                    Ok(format!("{}\n", guest_free.load(Ordering::SeqCst)))
                },
                || {
                    let engine = Engine::connect_cleanup(&f.candidate).unwrap();
                    engine
                        .request(Method::DELETE, "/v1.53/volumes/data", None)
                        .unwrap();
                    drop(engine);
                    assert_eq!(observer.scheduled(), 1);
                    make_due(&f.candidate);
                    let _build = (case == "build").then(|| {
                        crate::provider::image_build::image_fence(&f.candidate, libc::LOCK_SH)
                            .unwrap()
                    });
                    match case {
                        "start" => {
                            cancel_memory_return_for_start(&f.candidate);
                        }
                        "stopped" => {
                            let mut owner = f.owner.clone();
                            owner.phase = "stopped".into();
                            owner.save(&f.candidate).unwrap();
                        }
                        _ => {}
                    }
                    let _ = trim_scheduled(&f.candidate);
                },
            );
        }
    }

    /// Removals through a real connection: a cleanup that frees enough schedules one trim
    /// and never runs it under its own lease, a start schedules none, and the worker's later
    /// connection trims once.
    #[test]
    fn a_cleanup_connection_schedules_the_trim_that_a_later_lease_runs() {
        use crate::provider::engine::fixture::StorageObserver;
        use crate::provider::lifecycle::{make_due, trim_scheduled};
        const GIB_KIB: u64 = 1024 * 1024;
        for (cleanup, freed_kib, trim_fails, expected) in [
            (true, 256 * 1024, false, 1),
            (true, 256 * 1024 - 1, false, 0),
            (true, 256 * 1024, true, 1),
            (false, 256 * 1024, false, 0),
        ] {
            let f = PortableFixture::new();
            let observer = StorageObserver::new(&f.candidate);
            let calls = Arc::new(Mutex::new((GIB_KIB, Vec::<String>::new())));
            let (engine_calls, guest_calls) = (Arc::clone(&calls), Arc::clone(&calls));
            with_concurrent_provider(
                &f.candidate,
                move |method, path, _| match (&method, path) {
                    (&Method::GET, "/version") => Ok(version_json()),
                    (&Method::DELETE, _) => {
                        let mut calls = engine_calls.lock().unwrap();
                        // The first removal frees everything.
                        calls.0 = GIB_KIB + freed_kib;
                        calls.1.push("delete".into());
                        Ok(Value::Null)
                    }
                    _ => panic!("unexpected engine request {method} {path}"),
                },
                move |script, _, _| {
                    let mut calls = guest_calls.lock().unwrap();
                    if script.contains("fstrim /storage") {
                        calls.1.push("trim".into());
                        return if trim_fails {
                            Err(error("agent_protocol_uncertain", "Trim timed out."))
                        } else {
                            Ok(String::new())
                        };
                    }
                    assert!(script.starts_with("df "), "unexpected guest script");
                    calls.1.push("df".into());
                    Ok(format!("{}\n", calls.0))
                },
                || {
                    let engine = if cleanup {
                        Engine::connect_cleanup(&f.candidate).unwrap()
                    } else {
                        Engine::connect(&f.candidate).unwrap()
                    };
                    for path in ["/v1.53/volumes/data", "/v1.53/containers/web?v=true"] {
                        engine.request(Method::DELETE, path, None).unwrap();
                    }
                    // One reading precedes the first removal; nothing else runs until close.
                    assert_eq!(calls.lock().unwrap().1, ["df", "delete", "delete"]);
                    drop(engine);
                    let trims = |calls: &Mutex<(u64, Vec<String>)>| {
                        let calls = calls.lock().unwrap();
                        calls.1.iter().filter(|call| *call == "trim").count()
                    };
                    // The caller's lease is free before any trim runs.
                    assert_eq!((trims(&calls), observer.scheduled()), (0, expected));
                    if expected == 1 {
                        // Not due yet, as when a later cleanup moved it: it stays scheduled.
                        trim_scheduled(&f.candidate).unwrap();
                        assert_eq!(trims(&calls), 0);
                        make_due(&f.candidate);
                        // The worker gives way to another holder of the lease.
                        let holder = Engine::connect_cleanup(&f.candidate).unwrap();
                        assert_eq!(
                            trim_scheduled(&f.candidate).unwrap_err().code,
                            "provider_busy"
                        );
                        drop(holder);
                        trim_scheduled(&f.candidate).unwrap();
                        assert_eq!(trims(&calls), 1);
                        // Trimmed, or failed in this boot: neither runs again.
                        trim_scheduled(&f.candidate).unwrap();
                    }
                    assert_eq!((trims(&calls), observer.scheduled()), (expected, expected));
                },
            );
        }
    }

    // -------------------------------------------------------------------------
    // Finding 3: Probes — no unchecked process cache, retained old-digest check
    // across reboot + upgrade, and persistent v1 path rollback compatibility.
    // -------------------------------------------------------------------------

    #[cfg(feature = "native-http-probe")]
    #[test]
    fn probe_publish_checks_guest_presence_and_restages_after_same_boot_deletion() {
        let f = PortableFixture::new();
        let present = Arc::new(AtomicBool::new(false));
        let check_calls = Arc::new(AtomicUsize::new(0));
        let publish_calls = Arc::new(AtomicUsize::new(0));
        let present_e = Arc::clone(&present);
        let check_e = Arc::clone(&check_calls);
        let publish_e = Arc::clone(&publish_calls);

        with_concurrent_provider(
            &f.candidate,
            |method, path, _| match (&method, path) {
                (&Method::GET, "/version") => Ok(version_json()),
                _ => panic!("unexpected engine request {method} {path}"),
            },
            move |script, _args, input| {
                if script.contains("printf 'present\\n'") && input.is_none() {
                    check_e.fetch_add(1, Ordering::SeqCst);
                    return Ok(if present_e.load(Ordering::SeqCst) {
                        "present\n".into()
                    } else {
                        "missing\n".into()
                    });
                }
                if script.contains("launcher-ready-v1") && input.is_some() {
                    publish_e.fetch_add(1, Ordering::SeqCst);
                    present_e.store(true, Ordering::SeqCst);
                    return Ok("launcher-ready-v1\n".into());
                }
                panic!("unexpected guest execute");
            },
            || {
                let engine = Engine::connect(&f.candidate).unwrap();
                // 1. Cold start: CHECK_PUBLISHED -> missing -> PUBLISH stages on /storage.
                let first = probes::publish(&engine).unwrap();
                assert!(first.starts_with("/storage/hack-native-http-probe/"));
                assert_eq!(check_calls.load(Ordering::SeqCst), 1);
                assert_eq!(publish_calls.load(Ordering::SeqCst), 1);

                // 2. Warm same-boot start: CHECK_PUBLISHED -> present -> no payload upload.
                let second = probes::publish(&engine).unwrap();
                assert_eq!(second, first);
                assert_eq!(check_calls.load(Ordering::SeqCst), 2);
                assert_eq!(publish_calls.load(Ordering::SeqCst), 1);

                // 3. Same-boot deletion: CHECK_PUBLISHED -> missing -> re-stages cleanly!
                present.store(false, Ordering::SeqCst);
                let third = probes::publish(&engine).unwrap();
                assert_eq!(third, first);
                assert_eq!(check_calls.load(Ordering::SeqCst), 3);
                assert_eq!(publish_calls.load(Ordering::SeqCst), 2);
            },
        );
    }

    #[test]
    fn probe_ensure_published_handles_retained_old_digest_across_reboot_and_upgrade() {
        let f = PortableFixture::new();
        let old_hash = "1".repeat(64);
        let old_path = format!("/storage/hack-native-http-probe/{old_hash}");
        let mut receipt = base_receipt(&f, "ready-observed");
        receipt.resources.insert(
            "container:web".into(),
            container_resource(&f.run, "web", Some(&"2".repeat(64)), "running", None),
        );
        receipt.probes.insert(
            "web".into(),
            probes::Probe {
                config: HttpProbe {
                    port: 8080,
                    path: "/health".into(),
                    interval_ms: 1000,
                    timeout_ms: 1000,
                    retries: 3,
                    start_period_ms: 0,
                    start_interval_ms: None,
                    policy: None,
                },
                allocation: "a".repeat(32),
                generation: "b".repeat(32),
                binary: old_path.clone(),
                uid: 1000,
                gid: 1000,
                exec_id: Some("e".repeat(64)),
                started_ms: 1000,
                phase: "running".into(),
                start_interval_argv: true,
            },
        );
        // Unchanged v1 receipt format accepts /storage/hack-native-http-probe/<sha256>
        // and rejects tmpfs /run/hack-local/bin/... paths for rollback compatibility.
        probes::validate(&receipt).unwrap();
        let mut tmpfs_receipt = receipt.clone();
        tmpfs_receipt.probes.get_mut("web").unwrap().binary =
            format!("/run/hack-local/bin/http-probe-{old_hash}");
        assert_eq!(
            probes::validate(&tmpfs_receipt).unwrap_err().code,
            "graph_probe_receipt"
        );

        let state_path = f.root.join("state.json");
        state::write(&state_path, &receipt).unwrap();
        let original_bytes = fs::read(&state_path).unwrap();

        // Mode: 0 = present on /storage, 1 = missing, 2 = tampered (error).
        let mode = Arc::new(AtomicUsize::new(0));
        let checked_hashes = Arc::new(Mutex::new(Vec::<String>::new()));
        let mode_e = Arc::clone(&mode);
        let hashes_e = Arc::clone(&checked_hashes);

        with_concurrent_provider(
            &f.candidate,
            |method, path, _| match (&method, path) {
                (&Method::GET, "/version") => Ok(version_json()),
                _ => panic!("unexpected engine request {method} {path}"),
            },
            move |script, args, input| {
                assert!(script.contains("printf 'present\\n'"));
                assert!(input.is_none());
                hashes_e.lock().unwrap().push(args[0].to_owned());
                match mode_e.load(Ordering::SeqCst) {
                    0 => Ok("present\n".into()),
                    1 => Ok("missing\n".into()),
                    _ => Err(CandidateError::new(
                        "guest_command_failed",
                        "sha256 mismatch on retained helper",
                    )),
                }
            },
            || {
                let engine = Engine::connect(&f.candidate).unwrap();
                // 1. Retained old-digest container after reboot + upgrade: helper persists on
                //    /storage and passes integrity check -> ensure_published succeeds.
                probes::ensure_published(&engine, &receipt.probes).unwrap();
                assert_eq!(*checked_hashes.lock().unwrap(), vec![old_hash.clone()]);

                // 2. Retained old-digest binary missing on guest storage -> refuses cleanly
                //    with graph_probe_binary_missing BEFORE any restart receipt write.
                mode.store(1, Ordering::SeqCst);
                let missing = probes::ensure_published(&engine, &receipt.probes).unwrap_err();
                assert_eq!(missing.code, "graph_probe_binary_missing");
                assert_eq!(fs::read(&state_path).unwrap(), original_bytes);

                // 3. Tampered binary on guest storage -> refuses before any restart write.
                mode.store(2, Ordering::SeqCst);
                let tampered = probes::ensure_published(&engine, &receipt.probes).unwrap_err();
                assert_eq!(tampered.code, "guest_command_failed");
                assert_eq!(fs::read(&state_path).unwrap(), original_bytes);
            },
        );
    }

    // -------------------------------------------------------------------------
    // Finding 5: Shutdown all-disarmed barrier + fresh preflight reinspection,
    // per-effect mutable volume removal, and per-effect fenced recovery.
    // -------------------------------------------------------------------------

    #[test]
    fn shutdown_stop_selected_reinspects_after_all_disarmed_barrier_and_refuses_paused_sibling() {
        let f = PortableFixture::new();
        let id_a = "a".repeat(64);
        let id_b = "b".repeat(64);
        let mut receipt = base_receipt(&f, "ready-observed");
        let res_a = container_resource(
            &f.run,
            "a",
            Some(&id_a),
            "running",
            Some(RestartPolicy::Always),
        );
        let res_b = container_resource(
            &f.run,
            "b",
            Some(&id_b),
            "running",
            Some(RestartPolicy::Always),
        );
        receipt
            .resources
            .insert("container:a".into(), res_a.clone());
        receipt
            .resources
            .insert("container:b".into(), res_b.clone());
        state::write(&f.root.join("state.json"), &receipt).unwrap();

        #[derive(Default)]
        struct State {
            disarmed_a: bool,
            disarmed_b: bool,
            post_disarm_inspects_a: usize,
            post_disarm_inspects_b: usize,
            stop_calls: Vec<String>,
        }
        let state = Arc::new(Mutex::new(State::default()));
        let state_e = Arc::clone(&state);
        let receipt_e = receipt.clone();
        let id_a_e = id_a.clone();
        let id_b_e = id_b.clone();

        with_concurrent_provider(
            &f.candidate,
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                let mut st = state_e.lock().unwrap();
                if method == Method::POST && path == format!("/v1.53/containers/{id_a_e}/update") {
                    st.disarmed_a = true;
                    return Ok(json!({}));
                }
                if method == Method::POST && path == format!("/v1.53/containers/{id_b_e}/update") {
                    st.disarmed_b = true;
                    return Ok(json!({}));
                }
                if method == Method::GET && path == format!("/v1.53/containers/{id_a_e}/json") {
                    let restart = if st.disarmed_a { "no" } else { "always" };
                    if st.disarmed_a {
                        st.post_disarm_inspects_a += 1;
                    }
                    return Ok(inspected_container(
                        &receipt_e, &res_a, &id_a_e, "running", true, false, restart,
                    ));
                }
                if method == Method::GET && path == format!("/v1.53/containers/{id_b_e}/json") {
                    let restart = if st.disarmed_b { "no" } else { "always" };
                    // First inspect after disarm confirms verify_disarmed; the second inspect
                    // is the separate preflight after the all-disarmed barrier, where sibling B
                    // has been paused externally and MUST abort before ANY stop request!
                    let paused = if st.disarmed_b {
                        st.post_disarm_inspects_b += 1;
                        st.post_disarm_inspects_b >= 2
                    } else {
                        false
                    };
                    return Ok(inspected_container(
                        &receipt_e, &res_b, &id_b_e, "running", true, paused, restart,
                    ));
                }
                if method == Method::POST && path.contains("/stop") {
                    st.stop_calls.push(path.to_owned());
                    return Ok(Value::Null);
                }
                panic!("unexpected engine request {method} {path}");
            },
            |_, _, _| Ok(String::new()),
            || {
                let engine = Engine::connect_cleanup(&f.candidate).unwrap();
                let err = shutdown::stop_selected(&engine, &receipt, true).unwrap_err();
                assert_eq!(err.code, "graph_shutdown_uncertain");
                let st = state.lock().unwrap();
                assert!(
                    st.disarmed_a && st.disarmed_b,
                    "both siblings must disarm first"
                );
                assert!(
                    st.post_disarm_inspects_a >= 2 && st.post_disarm_inspects_b >= 2,
                    "separate preflight inspect must run after the all-disarmed barrier"
                );
                assert!(
                    st.stop_calls.is_empty(),
                    "no stop request may dispatch when post-disarm preflight sees a paused sibling: {:?}",
                    st.stop_calls
                );
            },
        );
    }

    #[test]
    fn mutable_volume_removal_and_fenced_recovery_stay_per_effect() {
        let f = PortableFixture::new();
        let mut receipt = base_receipt(&f, "ready-observed");
        let v1 = volume_resource(&f.run, "data1", "created");
        let v2 = volume_resource(&f.run, "data2", "created");
        receipt.resources.insert("volume:data1".into(), v1.clone());
        receipt.resources.insert("volume:data2".into(), v2.clone());

        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let deleted = Arc::new(Mutex::new(BTreeSet::<String>::new()));
        let replace_v2_foreign = Arc::new(AtomicBool::new(false));

        let log_e = Arc::clone(&log);
        let del_e = Arc::clone(&deleted);
        let foreign_e = Arc::clone(&replace_v2_foreign);
        let receipt_e = receipt.clone();
        let v1_name = v1.name.clone();
        let v2_name = v2.name.clone();
        let v1_labels = expected_labels(&receipt_e, &v1);
        let v2_labels = expected_labels(&receipt_e, &v2);

        with_concurrent_provider(
            &f.candidate,
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                log_e.lock().unwrap().push(format!("{method} {path}"));
                let mut del = del_e.lock().unwrap();
                for (name, labels, is_v2) in
                    [(&v1_name, &v1_labels, false), (&v2_name, &v2_labels, true)]
                {
                    let expected_path = format!("/v1.53/volumes/{name}");
                    if path == expected_path {
                        return match method {
                            Method::GET => {
                                if del.contains(name) {
                                    Err(CandidateError::new("engine_not_found", "absent"))
                                } else {
                                    let observed_labels =
                                        if is_v2 && foreign_e.load(Ordering::SeqCst) {
                                            json!({"hack.local.run": "foreign-run"})
                                        } else {
                                            labels.clone()
                                        };
                                    Ok(json!({
                                        "Name": name,
                                        "Driver": "local",
                                        "Labels": observed_labels
                                    }))
                                }
                            }
                            Method::DELETE => {
                                del.insert(name.clone());
                                Ok(Value::Null)
                            }
                            _ => panic!("unexpected {method} {path}"),
                        };
                    }
                }
                panic!("unexpected {method} {path}");
            },
            |_, _, _| Ok(String::new()),
            || {
                let engine = Engine::connect_cleanup(&f.candidate).unwrap();
                let vols = vec![
                    &receipt.resources["volume:data1"],
                    &receipt.resources["volume:data2"],
                ];

                // Part A1: Two mutable-name volumes execute strictly sequentially per effect
                // (inspect v1 -> delete v1 -> confirm v1 absent + forget_removed BEFORE inspecting v2).
                remove_owned_resources_parallel(&engine, &receipt, &vols, &|| Ok(())).unwrap();
                assert_eq!(
                    *log.lock().unwrap(),
                    vec![
                        format!("GET /v1.53/volumes/{}", v1.name),
                        format!("DELETE /v1.53/volumes/{}", v1.name),
                        format!("GET /v1.53/volumes/{}", v1.name),
                        format!("GET /v1.53/volumes/{}", v1.name),
                        format!("GET /v1.53/volumes/{}", v2.name),
                        format!("DELETE /v1.53/volumes/{}", v2.name),
                        format!("GET /v1.53/volumes/{}", v2.name),
                        format!("GET /v1.53/volumes/{}", v2.name),
                    ]
                );

                // Part A2: A same-name foreign replacement of v2 refuses BEFORE DELETE v2.
                log.lock().unwrap().clear();
                deleted.lock().unwrap().clear();
                replace_v2_foreign.store(true, Ordering::SeqCst);
                let err = remove_owned_resources_parallel(&engine, &receipt, &vols, &|| Ok(()))
                    .unwrap_err();
                assert_eq!(err.code, "graph_foreign_resource");
                assert!(
                    !log.lock()
                        .unwrap()
                        .contains(&format!("DELETE /v1.53/volumes/{}", v2.name)),
                    "replaced volume must never be deleted"
                );
            },
        );

        // Part B: cleanup_owned_fenced keeps independent recovery fences per-effect for
        // containers (never chunk-batching DELETE across a fence failure).
        let f2 = PortableFixture::new();
        let id1 = "1".repeat(64);
        let id2 = "2".repeat(64);
        let mut r2 = base_receipt(&f2, "ready-observed");
        let c1 = container_resource(&f2.run, "c1", Some(&id1), "stopped", None);
        let c2 = container_resource(&f2.run, "c2", Some(&id2), "stopped", None);
        r2.resources.insert("container:c1".into(), c1.clone());
        r2.resources.insert("container:c2".into(), c2.clone());
        state::write(&f2.root.join("state.json"), &r2).unwrap();

        let deleted_ids = Arc::new(Mutex::new(Vec::<String>::new()));
        let deleted_ids_e = Arc::clone(&deleted_ids);
        let c1_gone = Arc::new(AtomicBool::new(false));
        let c1_gone_e = Arc::clone(&c1_gone);
        let r2_e = r2.clone();
        let id1_e = id1.clone();
        let id2_e = id2.clone();

        with_concurrent_provider(
            &f2.candidate,
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{id1_e}/json") {
                    return if c1_gone_e.load(Ordering::SeqCst) {
                        Err(CandidateError::new("engine_not_found", "absent"))
                    } else {
                        Ok(inspected_container(
                            &r2_e, &c1, &id1_e, "exited", false, false, "no",
                        ))
                    };
                }
                if method == Method::GET && path == format!("/v1.53/containers/{id2_e}/json") {
                    return Ok(inspected_container(
                        &r2_e, &c2, &id2_e, "exited", false, false, "no",
                    ));
                }
                if method == Method::DELETE && path == format!("/v1.53/containers/{id1_e}?v=true") {
                    c1_gone_e.store(true, Ordering::SeqCst);
                    deleted_ids_e.lock().unwrap().push(id1_e.clone());
                    return Ok(Value::Null);
                }
                if method == Method::DELETE && path == format!("/v1.53/containers/{id2_e}?v=true") {
                    deleted_ids_e.lock().unwrap().push(id2_e.clone());
                    return Ok(Value::Null);
                }
                panic!("unexpected {method} {path}");
            },
            |_, _, _| Ok(String::new()),
            || {
                let engine = Engine::connect_cleanup(&f2.candidate).unwrap();
                let c1_gone_fence = Arc::clone(&c1_gone);
                let err = cleanup_owned_fenced(
                    &f2.candidate,
                    &engine,
                    r2,
                    &f2.root,
                    false,
                    false,
                    move || {
                        if c1_gone_fence.load(Ordering::SeqCst) {
                            Err(CandidateError::new(
                                "recovery_fence_lost",
                                "Host witness changed after c1 removal.",
                            ))
                        } else {
                            Ok(())
                        }
                    },
                )
                .unwrap_err();
                assert_eq!(err.code, "recovery_fence_lost");
                assert_eq!(
                    *deleted_ids.lock().unwrap(),
                    vec![id1],
                    "c2 must not be deleted after recovery fence fails following c1"
                );
            },
        );
    }

    // -------------------------------------------------------------------------
    // Finding 6: Partial-create durability error preservation and two-sibling
    // wave crash recovery on both sides of Wave Commit 2 (pre- and post-ID).
    // -------------------------------------------------------------------------

    fn make_wave_session<'a>(
        f: &PortableFixture,
        engine: Engine<'a>,
        services: &[&str],
    ) -> Session<'a, 'static> {
        let mut receipt = base_receipt(f, "preparing");
        let mut configs = BTreeMap::new();
        let mut expected_environment = BTreeMap::new();
        for &svc in services {
            let res = container_resource(&f.run, svc, None, "reserved", None);
            let labels = expected_labels(&receipt, &res);
            configs.insert(
                svc.to_owned(),
                json!({
                    "Image": res.image,
                    "Env": [],
                    "Labels": labels,
                    "StopTimeout": 10,
                    "StopSignal": "SIGTERM",
                    "HostConfig": {
                        "RestartPolicy": { "Name": "no", "MaximumRetryCount": 0 }
                    }
                }),
            );
            expected_environment.insert(
                svc.to_owned(),
                image_environment::compose(&Value::Null, &json!([])).unwrap(),
            );
            receipt.resources.insert(format!("container:{svc}"), res);
        }
        state::write(&f.root.join("state.json"), &receipt).unwrap();
        Session {
            startup: None,
            engine,
            root: f.root.clone(),
            receipt,
            configs,
            default_health_cadence: BTreeMap::new(),
            expected_environment,
            restarting: false,
            fresh_cache_completion: false,
            cache_initializers: BTreeMap::new(),
            environments: BTreeMap::new(),
            leases: BTreeMap::new(),
            launcher: None,
            probe_findings: BTreeMap::new(),
            below_goal: Vec::new(),
        }
    }

    #[test]
    fn start_wave_partial_create_preserves_first_durability_error() {
        let f = PortableFixture::new();
        let _restore_mode = ModeRestore(f.root.clone(), 0o700);
        let id_a = "a".repeat(64);
        let created_a: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let created_a_e = Arc::clone(&created_a);
        let id_a_e = id_a.clone();
        let root_e = f.root.clone();

        with_concurrent_provider(
            &f.candidate,
            move |method, path, body| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::POST && path.starts_with("/v1.53/containers/create?name=") {
                    let name = path.split_once('=').unwrap().1;
                    if name.ends_with("-a") {
                        let config = body.unwrap().clone();
                        let inspected = json!({
                            "Id": id_a_e,
                            "Name": format!("/{name}"),
                            "Image": config["Image"],
                            "Config": config,
                            "HostConfig": config["HostConfig"],
                            "State": {"Status": "created", "Running": false, "Paused": false, "Restarting": false, "Dead": false, "OOMKilled": false, "Pid": 0, "ExitCode": 0}
                        });
                        *created_a_e.lock().unwrap() = Some(inspected);
                        return Ok(json!({"Id": id_a_e}));
                    }
                    // Sibling B refuses create; make receipt dir read-only so the partial-create
                    // durability commit in Session::start_wave fails with PermissionDenied.
                    fs::set_permissions(&root_e, fs::Permissions::from_mode(0o500)).unwrap();
                    return Err(CandidateError::new(
                        "engine_create_refused",
                        "Sibling B create refused by fixture.",
                    ));
                }
                if method == Method::GET && path == format!("/v1.53/containers/{id_a_e}/json") {
                    return Ok(created_a_e.lock().unwrap().clone().unwrap());
                }
                if method == Method::GET
                    && path.starts_with("/v1.53/containers/")
                    && path.ends_with("/json")
                {
                    return Err(CandidateError::new("engine_not_found", "absent"));
                }
                panic!("unexpected {method} {path}");
            },
            |_, _, _| Ok(String::new()),
            || {
                let engine = Engine::connect(&f.candidate).unwrap();
                let mut session = make_wave_session(&f, engine, &["a", "b"]);
                session.record_start_wave_intent(&["a", "b"]).unwrap();
                let err = session
                    .start_wave(&["a", "b"])
                    .expect_err("partial-create durability error must be preserved as Err");
                // Restore write permissions before assertions/cleanup.
                fs::set_permissions(&f.root, fs::Permissions::from_mode(0o700)).unwrap();
                assert_ne!(
                    err.code, "graph_journal_uncertain",
                    "first durability error must not be masked by a pending-file collision"
                );
                assert_eq!(err.code, "provider_state", "unexpected error: {err:?}");
            },
        );
    }

    #[test]
    fn start_wave_two_sibling_crash_recovery_both_sides_of_id_commit() {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum CrashSide {
            BeforeIdCommit,
            AfterIdCommit,
        }

        for side in [CrashSide::BeforeIdCommit, CrashSide::AfterIdCommit] {
            let f = PortableFixture::new();
            let id_a = "a".repeat(64);
            let id_b = "b".repeat(64);
            let other_id = "f".repeat(64);
            let other_name = "hkg-otherproj-web".to_owned();

            // Shared fake engine holding created containers plus an unrelated sibling project.
            let containers: Arc<Mutex<HashMap<String, Value>>> =
                Arc::new(Mutex::new(HashMap::new()));
            containers.lock().unwrap().insert(
                other_id.clone(),
                json!({
                    "Id": other_id,
                    "Name": format!("/{other_name}"),
                    "Image": format!("sha256:{}", "9".repeat(64)),
                    "Config": {
                        "Image": format!("sha256:{}", "9".repeat(64)),
                        "Labels": {"hack.local.run": "unrelated-project-run"},
                        "Env": [],
                        "StopTimeout": 10,
                        "StopSignal": "SIGTERM"
                    },
                    "HostConfig": {"RestartPolicy": {"Name": "no", "MaximumRetryCount": 0}},
                    "State": {"Status": "running", "Running": true, "Paused": false, "Restarting": false, "Dead": false, "OOMKilled": false, "Pid": 99, "ExitCode": 0}
                }),
            );
            let stopped_ids = Arc::new(Mutex::new(BTreeSet::<String>::new()));

            let containers_e = Arc::clone(&containers);
            let stopped_e = Arc::clone(&stopped_ids);
            let id_a_e = id_a.clone();
            let id_b_e = id_b.clone();
            let other_id_e = other_id.clone();

            with_concurrent_provider(
                &f.candidate,
                move |method, path, body| {
                    if method == Method::GET && path == "/version" {
                        return Ok(version_json());
                    }
                    let mut map = containers_e.lock().unwrap();
                    if method == Method::POST && path.starts_with("/v1.53/containers/create?name=")
                    {
                        let name = path.split_once('=').unwrap().1;
                        let id = if name.ends_with("-a") {
                            id_a_e.clone()
                        } else {
                            id_b_e.clone()
                        };
                        let config = body.unwrap().clone();
                        map.insert(
                            id.clone(),
                            json!({
                                "Id": id,
                                "Name": format!("/{name}"),
                                "Image": config["Image"],
                                "Config": config,
                                "HostConfig": config["HostConfig"],
                                "State": {"Status": "created", "Running": false, "Paused": false, "Restarting": false, "Dead": false, "OOMKilled": false, "Pid": 0, "ExitCode": 0}
                            }),
                        );
                        if side == CrashSide::BeforeIdCommit {
                            // Container was created on the engine, but reply/crash happened
                            // BEFORE Wave Commit 2 wrote the container ID to state.json.
                            return Err(CandidateError::new(
                                "engine_transport",
                                "Simulated crash before Wave Commit 2 ID durability.",
                            ));
                        }
                        return Ok(json!({"Id": id}));
                    }
                    if method == Method::GET
                        && path.starts_with("/v1.53/containers/")
                        && path.ends_with("/json")
                    {
                        let target = path
                            .strip_prefix("/v1.53/containers/")
                            .unwrap()
                            .strip_suffix("/json")
                            .unwrap();
                        if let Some(v) = map.get(target) {
                            return Ok(v.clone());
                        }
                        if let Some(v) = map
                            .values()
                            .find(|v| v["Name"].as_str() == Some(&format!("/{target}")))
                        {
                            return Ok(v.clone());
                        }
                        return Err(CandidateError::new("engine_not_found", "absent"));
                    }
                    if method == Method::POST
                        && path.starts_with("/v1.53/containers/")
                        && path.ends_with("/start")
                    {
                        let target = path
                            .strip_prefix("/v1.53/containers/")
                            .unwrap()
                            .strip_suffix("/start")
                            .unwrap();
                        if target == id_a_e {
                            let c = map.get_mut(target).unwrap();
                            c["State"]["Status"] = json!("running");
                            c["State"]["Running"] = json!(true);
                            c["State"]["Pid"] = json!(42);
                            return Ok(Value::Null);
                        }
                        // Sibling B crashes mid-start AFTER Wave Commit 2 committed both IDs.
                        return Err(CandidateError::new(
                            "engine_transport",
                            "Simulated crash after Wave Commit 2 ID durability.",
                        ));
                    }
                    if method == Method::POST && path.contains("/stop") {
                        let target = path
                            .strip_prefix("/v1.53/containers/")
                            .unwrap()
                            .split("/stop")
                            .next()
                            .unwrap();
                        assert_ne!(
                            target, other_id_e,
                            "unrelated sibling project must never be stopped"
                        );
                        let c = map.get_mut(target).unwrap();
                        c["State"]["Status"] = json!("exited");
                        c["State"]["Running"] = json!(false);
                        c["State"]["Pid"] = json!(0);
                        stopped_e.lock().unwrap().insert(target.to_owned());
                        return Ok(Value::Null);
                    }
                    if method == Method::DELETE && path.starts_with("/v1.53/containers/") {
                        let target = path
                            .strip_prefix("/v1.53/containers/")
                            .unwrap()
                            .split('?')
                            .next()
                            .unwrap();
                        assert_ne!(
                            target, other_id_e,
                            "unrelated sibling project must never be removed"
                        );
                        map.remove(target);
                        return Ok(Value::Null);
                    }
                    panic!("unexpected {method} {path}");
                },
                |script, _, _| {
                    if script.contains(STORAGE_BARRIER_DONE.trim()) {
                        Ok(STORAGE_BARRIER_DONE.to_owned())
                    } else {
                        Ok(String::new())
                    }
                },
                || {
                    let engine = Engine::connect(&f.candidate).unwrap();
                    let mut session = make_wave_session(&f, engine, &["a", "b"]);
                    session.record_start_wave_intent(&["a", "b"]).unwrap();
                    let outcomes = session.start_wave(&["a", "b"]).unwrap();
                    assert_eq!(outcomes.len(), 2);

                    // Verify on-disk receipt state BEFORE cleanup (no premature ready / AllStarted).
                    let persisted: Receipt =
                        serde_json::from_slice(&fs::read(f.root.join("state.json")).unwrap())
                            .unwrap();
                    assert!(
                        persisted.phase != "started-observed"
                            && persisted.phase != "ready-observed",
                        "no aggregate started acknowledgement before synced receipt: {}",
                        persisted.phase
                    );
                    match side {
                        CrashSide::BeforeIdCommit => {
                            assert_eq!(persisted.resources["container:a"].id, None);
                            assert_eq!(persisted.resources["container:b"].id, None);
                            assert_eq!(persisted.resources["container:a"].phase, "create-intent");
                            assert_eq!(persisted.resources["container:b"].phase, "create-intent");
                        }
                        CrashSide::AfterIdCommit => {
                            assert_eq!(
                                persisted.resources["container:a"].id.as_deref(),
                                Some(id_a.as_str())
                            );
                            assert_eq!(
                                persisted.resources["container:b"].id.as_deref(),
                                Some(id_b.as_str())
                            );
                            assert_eq!(persisted.resources["container:a"].phase, "start-intent");
                            assert_eq!(persisted.resources["container:b"].phase, "start-intent");
                        }
                    }

                    // Drop Session (process death), then recover with cleanup_owned.
                    drop(session);
                    let cleanup_engine = Engine::connect_cleanup(&f.candidate).unwrap();
                    let cleaned =
                        cleanup_owned(&f.candidate, &cleanup_engine, persisted, &f.root, false)
                            .unwrap();
                    assert_eq!(cleaned.phase, "stopped-data-retained");

                    // Both siblings are stopped/absent; unrelated sibling project is untouched.
                    let remaining = containers.lock().unwrap();
                    assert!(!remaining.contains_key(&id_a), "sibling a must be absent");
                    assert!(!remaining.contains_key(&id_b), "sibling b must be absent");
                    assert!(
                        remaining.contains_key(&other_id)
                            && remaining[&other_id]["State"]["Running"] == true,
                        "unrelated sibling project must remain running and untouched"
                    );
                    if side == CrashSide::AfterIdCommit {
                        assert!(
                            stopped_ids.lock().unwrap().contains(&id_a),
                            "running sibling a must be stopped before removal"
                        );
                    }
                },
            );
        }
    }

    // -------------------------------------------------------------------------
    // Round 2 Finding 1: Fallible scoped worker creation settles already-launched
    // siblings before returning and preserves committed intent for recovery.
    // -------------------------------------------------------------------------

    #[test]
    fn start_wave_spawn_failure_settles_inflight_sibling_and_cleanup_uses_committed_intent() {
        let f = PortableFixture::new();
        let id_a = "1".repeat(64);
        let id_b = "2".repeat(64);
        let containers: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(HashMap::new()));
        let a_start_settled = Arc::new(AtomicBool::new(false));
        let stopped_ids: Arc<Mutex<BTreeSet<String>>> = Arc::new(Mutex::new(BTreeSet::new()));

        let containers_e = Arc::clone(&containers);
        let settled_e = Arc::clone(&a_start_settled);
        let stopped_e = Arc::clone(&stopped_ids);
        let id_a_e = id_a.clone();
        let id_b_e = id_b.clone();
        let run_e = f.run.clone();

        with_concurrent_provider(
            &f.candidate,
            move |method, path, body| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::POST && path.starts_with("/v1.53/containers/create?name=") {
                    let name = path.strip_prefix("/v1.53/containers/create?name=").unwrap();
                    let body = body.unwrap();
                    let id = if name == format!("hkg-{}-a", &run_e[..8]) {
                        id_a_e.clone()
                    } else if name == format!("hkg-{}-b", &run_e[..8]) {
                        id_b_e.clone()
                    } else {
                        panic!("unexpected container create {name}");
                    };
                    let inspected = json!({
                        "Id": id,
                        "Name": format!("/{name}"),
                        "Image": body["Image"],
                        "Config": {
                            "Image": body["Image"],
                            "Labels": body["Labels"],
                            "Env": body["Env"],
                            "StopTimeout": 10,
                            "StopSignal": "SIGTERM"
                        },
                        "HostConfig": body["HostConfig"],
                        "State": {
                            "Status": "created",
                            "Running": false,
                            "Paused": false,
                            "Restarting": false,
                            "Dead": false,
                            "OOMKilled": false,
                            "Pid": 0,
                            "ExitCode": 0
                        }
                    });
                    containers_e.lock().unwrap().insert(id.clone(), inspected);
                    return Ok(json!({"Id": id}));
                }
                if method == Method::GET
                    && path.starts_with("/v1.53/containers/")
                    && path.ends_with("/json")
                {
                    let target = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .strip_suffix("/json")
                        .unwrap();
                    let map = containers_e.lock().unwrap();
                    if let Some(v) = map.get(target) {
                        return Ok(v.clone());
                    }
                    if let Some(v) = map
                        .values()
                        .find(|v| v["Name"].as_str() == Some(&format!("/{target}")))
                    {
                        return Ok(v.clone());
                    }
                    return Err(CandidateError::new("engine_not_found", "absent"));
                }
                if method == Method::POST
                    && path.starts_with("/v1.53/containers/")
                    && path.ends_with("/start")
                {
                    let target = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .strip_suffix("/start")
                        .unwrap();
                    assert_eq!(
                        target, id_a_e,
                        "only the already-spawned first sibling should dispatch start"
                    );
                    // Hold sibling A in flight past sibling B's failed worker spawn so
                    // we prove `run_scoped_batch` joins sibling A before returning.
                    std::thread::sleep(Duration::from_millis(60));
                    let mut map = containers_e.lock().unwrap();
                    let c = map.get_mut(target).unwrap();
                    c["State"]["Status"] = json!("running");
                    c["State"]["Running"] = json!(true);
                    c["State"]["Pid"] = json!(42);
                    settled_e.store(true, Ordering::SeqCst);
                    return Ok(Value::Null);
                }
                if method == Method::POST && path.contains("/stop") {
                    let target = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .split("/stop")
                        .next()
                        .unwrap();
                    let mut map = containers_e.lock().unwrap();
                    let c = map.get_mut(target).unwrap();
                    c["State"]["Status"] = json!("exited");
                    c["State"]["Running"] = json!(false);
                    c["State"]["Pid"] = json!(0);
                    stopped_e.lock().unwrap().insert(target.to_owned());
                    return Ok(Value::Null);
                }
                if method == Method::DELETE && path.starts_with("/v1.53/containers/") {
                    let target = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .split('?')
                        .next()
                        .unwrap();
                    containers_e.lock().unwrap().remove(target);
                    return Ok(Value::Null);
                }
                panic!("unexpected {method} {path}");
            },
            |script, _, _| {
                if script.contains(STORAGE_BARRIER_DONE.trim()) {
                    Ok(STORAGE_BARRIER_DONE.to_owned())
                } else {
                    Ok(String::new())
                }
            },
            || {
                let engine = Engine::connect(&f.candidate).unwrap();
                let mut session = make_wave_session(&f, engine, &["a", "b"]);
                session.record_start_wave_intent(&["a", "b"]).unwrap();

                let outcomes = with_scoped_spawn_failure_at("start_containers", 1, || {
                    session.start_wave(&["a", "b"]).unwrap()
                });
                // Sibling A MUST already have settled before `start_wave` returned.
                assert!(
                    a_start_settled.load(Ordering::SeqCst),
                    "in-flight first sibling must finish and join before start_wave returns"
                );
                assert_eq!(outcomes.len(), 2);
                assert!(matches!(outcomes[0], execution::WaveStartOutcome::Started));
                match &outcomes[1] {
                    execution::WaveStartOutcome::Failed(err) => {
                        assert!(
                            err.message.contains("spawn failed"),
                            "expected spawn failure message, got: {}",
                            err.message
                        );
                    }
                    other => panic!("expected Failed on sibling b, got {other:?}"),
                }

                // Record wave outcomes and failed-retained phase as the normal caller does.
                session
                    .record_start_wave_outcomes(&[
                        ("a", execution::WaveRecordOutcome::Started),
                        ("b", execution::WaveRecordOutcome::Uncertain),
                    ])
                    .unwrap();
                session.retain_failed_receipt().unwrap();

                let persisted: Receipt =
                    serde_json::from_slice(&fs::read(f.root.join("state.json")).unwrap()).unwrap();
                assert_eq!(persisted.phase, "failed-retained");
                assert_eq!(
                    persisted.resources["container:a"].id.as_deref(),
                    Some(id_a.as_str())
                );
                assert_eq!(
                    persisted.resources["container:b"].id.as_deref(),
                    Some(id_b.as_str())
                );
                drop(session);

                // Cleanup recovers cleanly from the committed receipt: stops running A
                // and removes both A and B.
                let cleanup_engine = Engine::connect_cleanup(&f.candidate).unwrap();
                let cleaned =
                    cleanup_owned(&f.candidate, &cleanup_engine, persisted, &f.root, false)
                        .unwrap();
                assert_eq!(cleaned.phase, "stopped-data-retained");
                assert!(stopped_ids.lock().unwrap().contains(&id_a));
                assert!(containers.lock().unwrap().is_empty());
            },
        );
    }

    #[test]
    fn record_start_wave_intent_preserves_preallocated_probes() {
        let f = PortableFixture::new();
        let probe_binary = format!("/storage/hack-native-http-probe/{}", "c".repeat(64));
        with_concurrent_provider(
            &f.candidate,
            move |method, path, _body| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET && path.starts_with("/v1.53/containers/") {
                    return Err(CandidateError::new("engine_not_found", "not found"));
                }
                panic!("unexpected engine call {method} {path}");
            },
            |_script, _args, _input| panic!("unexpected guest call"),
            || {
                let engine = Engine::connect(&f.candidate).unwrap();
                let mut session = make_wave_session(&f, engine, &["a", "b"]);
                let probe_template = |allocation: &str, phase: &str| probes::Probe {
                    config: HttpProbe {
                        port: 8080,
                        path: "/health".into(),
                        interval_ms: 1000,
                        timeout_ms: 1000,
                        retries: 3,
                        start_period_ms: 0,
                        start_interval_ms: None,
                        policy: None,
                    },
                    allocation: allocation.into(),
                    generation: "d".repeat(32),
                    binary: probe_binary.clone(),
                    uid: 1000,
                    gid: 1000,
                    exec_id: None,
                    started_ms: 0,
                    phase: phase.into(),
                    start_interval_argv: true,
                };
                // Service `a` was already pre-allocated during storage creation; service `b`
                // remained `reserved`.
                session
                    .receipt
                    .probes
                    .insert("a".into(), probe_template(&"1".repeat(32), "allocated"));
                session
                    .receipt
                    .probes
                    .insert("b".into(), probe_template(&"2".repeat(32), "reserved"));
                session.save().unwrap();

                session.record_start_wave_intent(&["a", "b"]).unwrap();

                assert_eq!(
                    session.receipt.probes["a"].phase, "allocated",
                    "pre-allocated probe must stay allocated and skip duplicate create"
                );
                assert_eq!(
                    session.receipt.probes["b"].phase, "allocation-intent",
                    "reserved probe must advance to allocation-intent"
                );
                let persisted: Receipt =
                    serde_json::from_slice(&fs::read(f.root.join("state.json")).unwrap()).unwrap();
                assert_eq!(persisted.probes["a"].phase, "allocated");
                assert_eq!(persisted.probes["b"].phase, "allocation-intent");
            },
        );
    }

    #[test]
    fn create_storage_resources_preallocates_probes_and_skips_duplicate_create_in_wave() {
        let f = PortableFixture::new();
        let net_id = "9".repeat(64);
        let ctr_id = "8".repeat(64);
        let exec_id = "7".repeat(64);
        let probe_binary = format!("/storage/hack-native-http-probe/{}", "c".repeat(64));
        let networks: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(HashMap::new()));
        let containers: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(HashMap::new()));
        let probe_actions: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        let networks_e = Arc::clone(&networks);
        let containers_e = Arc::clone(&containers);
        let probe_actions_g = Arc::clone(&probe_actions);
        let net_id_e = net_id.clone();
        let ctr_id_e = ctr_id.clone();
        let exec_id_e = exec_id.clone();

        with_concurrent_provider(
            &f.candidate,
            move |method, path, body| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET && path.starts_with("/v1.53/networks/") {
                    let key = path.strip_prefix("/v1.53/networks/").unwrap();
                    return networks_e
                        .lock()
                        .unwrap()
                        .get(key)
                        .cloned()
                        .ok_or_else(|| CandidateError::new("engine_not_found", "not found"));
                }
                if method == Method::POST && path == "/v1.53/networks/create" {
                    let body = body.unwrap();
                    let name = body["Name"].as_str().unwrap().to_owned();
                    let inspected = json!({
                        "Id": net_id_e,
                        "Name": name,
                        "Driver": "bridge",
                        "Internal": false,
                        "Labels": body["Labels"],
                    });
                    let mut map = networks_e.lock().unwrap();
                    map.insert(net_id_e.clone(), inspected.clone());
                    map.insert(name, inspected);
                    return Ok(json!({ "Id": net_id_e }));
                }
                if method == Method::GET
                    && path.starts_with("/v1.53/containers/")
                    && path.ends_with("/json")
                {
                    let key = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .strip_suffix("/json")
                        .unwrap();
                    return containers_e
                        .lock()
                        .unwrap()
                        .get(key)
                        .cloned()
                        .ok_or_else(|| CandidateError::new("engine_not_found", "not found"));
                }
                if method == Method::POST && path.starts_with("/v1.53/containers/create?name=") {
                    let name = path.strip_prefix("/v1.53/containers/create?name=").unwrap();
                    let body = body.unwrap();
                    let inspected = json!({
                        "Id": ctr_id_e,
                        "Name": format!("/{name}"),
                        "Image": body["Image"],
                        "Config": {
                            "Image": body["Image"],
                            "Labels": body["Labels"],
                            "Env": body["Env"],
                            "StopTimeout": 10,
                            "StopSignal": "SIGTERM"
                        },
                        "HostConfig": body["HostConfig"],
                        "State": {
                            "Status": "created",
                            "Running": false,
                            "Paused": false,
                            "Restarting": false,
                            "Dead": false,
                            "ExitCode": 0
                        }
                    });
                    let mut map = containers_e.lock().unwrap();
                    map.insert(ctr_id_e.clone(), inspected.clone());
                    map.insert(name.to_owned(), inspected);
                    return Ok(json!({ "Id": ctr_id_e }));
                }
                if method == Method::POST && path == format!("/v1.53/containers/{ctr_id_e}/start") {
                    return Ok(Value::Null);
                }
                if method == Method::POST && path == format!("/v1.53/containers/{ctr_id_e}/exec") {
                    return Ok(json!({ "Id": exec_id_e }));
                }
                if method == Method::POST && path == format!("/v1.53/exec/{exec_id_e}/start") {
                    return Ok(Value::Null);
                }
                panic!("unexpected engine call {method} {path}");
            },
            move |_script, args, _input| {
                let action = args[0].to_owned();
                let mut actions = probe_actions_g.lock().unwrap();
                assert!(
                    !(action == "create" && actions.iter().any(|seen| seen == "create")),
                    "start_wave must not re-run probe create after preallocation"
                );
                actions.push(action);
                Ok("probe-storage-ready\n".into())
            },
            || {
                let engine = Engine::connect(&f.candidate).unwrap();
                let mut session = make_wave_session(&f, engine, &["web"]);
                session.configs.get_mut("web").unwrap()["HostConfig"]["Mounts"] = json!([]);
                let net = Resource {
                    routing: None,
                    loopback_ports: Vec::new(),
                    networks: None,
                    outbound: true,
                    cache: None,
                    cache_provenance: None,
                    disposable_caches: Vec::new(),
                    restart_policy: None,
                    kind: Kind::Network,
                    key: "default".into(),
                    name: format!("hkg-{}-default", &f.run[..8]),
                    id: None,
                    cleanup_observed_create: false,
                    image: None,
                    phase: "reserved".into(),
                    amd64_emulation: None,
                };
                session
                    .receipt
                    .resources
                    .insert("network:default".into(), net);
                session.receipt.probes.insert(
                    "web".into(),
                    probes::Probe {
                        config: HttpProbe {
                            port: 8080,
                            path: "/health".into(),
                            interval_ms: 1000,
                            timeout_ms: 1000,
                            retries: 3,
                            start_period_ms: 0,
                            start_interval_ms: None,
                            policy: None,
                        },
                        allocation: "1".repeat(32),
                        generation: "2".repeat(32),
                        binary: probe_binary.clone(),
                        uid: 0,
                        gid: 0,
                        exec_id: None,
                        started_ms: 0,
                        phase: "reserved".into(),
                        start_interval_argv: true,
                    },
                );
                session.save().unwrap();

                let mut created_volumes = BTreeSet::new();
                session
                    .create_storage_resources_with_preallocate(
                        &["network:default".into()],
                        false,
                        &mut created_volumes,
                        true,
                    )
                    .unwrap();
                assert_eq!(
                    session.receipt.resources["network:default"].phase,
                    "created"
                );
                assert_eq!(
                    session.receipt.resources["network:default"].id.as_deref(),
                    Some(net_id.as_str())
                );
                assert_eq!(session.receipt.probes["web"].phase, "allocated");
                assert_eq!(*probe_actions.lock().unwrap(), vec!["create".to_owned()]);

                session.record_start_wave_intent(&["web"]).unwrap();
                assert_eq!(session.receipt.probes["web"].phase, "allocated");
                let outcomes = session.start_wave(&["web"]).unwrap();
                assert!(matches!(
                    outcomes.as_slice(),
                    [execution::WaveStartOutcome::Started]
                ));
                assert_eq!(session.receipt.probes["web"].phase, "starting");
                session
                    .record_start_wave_outcomes(&[("web", execution::WaveRecordOutcome::Started)])
                    .unwrap();
                assert_eq!(session.receipt.probes["web"].phase, "running");
                assert_eq!(
                    session.receipt.probes["web"].exec_id.as_deref(),
                    Some(exec_id.as_str())
                );
                assert_eq!(*probe_actions.lock().unwrap(), vec!["create".to_owned()]);
            },
        );
    }

    #[test]
    fn create_storage_resources_probe_preallocation_failure_and_partial_cleanup() {
        let probe_binary = format!("/storage/hack-native-http-probe/{}", "c".repeat(64));
        let make_network = |run: &str| Resource {
            routing: None,
            loopback_ports: Vec::new(),
            networks: None,
            outbound: true,
            cache: None,
            cache_provenance: None,
            disposable_caches: Vec::new(),
            restart_policy: None,
            kind: Kind::Network,
            key: "default".into(),
            name: format!("hkg-{}-default", &run[..8]),
            id: None,
            cleanup_observed_create: false,
            image: None,
            phase: "reserved".into(),
            amd64_emulation: None,
        };
        let make_probe = |binary: &str| probes::Probe {
            config: HttpProbe {
                port: 8080,
                path: "/health".into(),
                interval_ms: 1000,
                timeout_ms: 1000,
                retries: 3,
                start_period_ms: 0,
                start_interval_ms: None,
                policy: None,
            },
            allocation: "3".repeat(32),
            generation: "4".repeat(32),
            binary: binary.into(),
            uid: 0,
            gid: 0,
            exec_id: None,
            started_ms: 0,
            phase: "reserved".into(),
            start_interval_argv: true,
        };

        // Case A: network create fails while probe preallocation succeeds ->
        // probe is persisted as `allocated`, error propagates, and cleanup retires the probe.
        {
            let f = PortableFixture::new();
            let probe_actions: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let probe_actions_g = Arc::clone(&probe_actions);
            with_concurrent_provider(
                &f.candidate,
                move |method, path, _body| {
                    if method == Method::GET && path == "/version" {
                        return Ok(version_json());
                    }
                    if method == Method::GET
                        && (path.starts_with("/v1.53/networks/")
                            || path.starts_with("/v1.53/containers/"))
                    {
                        return Err(CandidateError::new("engine_not_found", "not found"));
                    }
                    if method == Method::POST && path == "/v1.53/networks/create" {
                        return Err(CandidateError::new("engine_error", "network create failed"));
                    }
                    panic!("unexpected engine call {method} {path}");
                },
                move |script, args, _input| {
                    if script == STORAGE_BARRIER {
                        return Ok(STORAGE_BARRIER_DONE.into());
                    }
                    if script.contains("probe-storage-ready") {
                        probe_actions_g.lock().unwrap().push(args[0].to_owned());
                        Ok("probe-storage-ready\n".into())
                    } else {
                        Ok(String::new())
                    }
                },
                || {
                    let engine = Engine::connect(&f.candidate).unwrap();
                    let mut session = make_wave_session(&f, engine, &["web"]);
                    session.configs.get_mut("web").unwrap()["HostConfig"]["Mounts"] = json!([]);
                    session
                        .receipt
                        .resources
                        .insert("network:default".into(), make_network(&f.run));
                    session
                        .receipt
                        .probes
                        .insert("web".into(), make_probe(&probe_binary));
                    session.save().unwrap();

                    let mut created_volumes = BTreeSet::new();
                    let err = session
                        .create_storage_resources_with_preallocate(
                            &["network:default".into()],
                            false,
                            &mut created_volumes,
                            true,
                        )
                        .unwrap_err();
                    assert_eq!(err.code, "engine_error");
                    session.retain_failed_receipt().unwrap();
                    let persisted: Receipt =
                        serde_json::from_slice(&fs::read(f.root.join("state.json")).unwrap())
                            .unwrap();
                    assert_eq!(
                        persisted.resources["network:default"].phase,
                        "create-intent"
                    );
                    assert_eq!(persisted.probes["web"].phase, "allocated");
                    drop(session);

                    let cleanup_engine = Engine::connect_cleanup(&f.candidate).unwrap();
                    let cleaned =
                        cleanup_owned(&f.candidate, &cleanup_engine, persisted, &f.root, false)
                            .unwrap();
                    assert_eq!(cleaned.probes["web"].phase, "retired");
                    assert_eq!(
                        *probe_actions.lock().unwrap(),
                        vec!["create".to_owned(), "remove".to_owned()]
                    );
                },
            );
        }

        // Case B: network create succeeds while probe preallocation fails ->
        // network ID is persisted as `created`, probe stays `allocation-intent`,
        // error propagates, and cleanup removes the network and retires the probe.
        {
            let f = PortableFixture::new();
            let net_id = "6".repeat(64);
            let networks: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(HashMap::new()));
            let deleted_nets: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let probe_actions: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let networks_e = Arc::clone(&networks);
            let deleted_nets_e = Arc::clone(&deleted_nets);
            let probe_actions_g = Arc::clone(&probe_actions);
            let net_id_e = net_id.clone();

            with_concurrent_provider(
                &f.candidate,
                move |method, path, body| {
                    if method == Method::GET && path == "/version" {
                        return Ok(version_json());
                    }
                    if method == Method::GET && path.starts_with("/v1.53/networks/") {
                        let key = path.strip_prefix("/v1.53/networks/").unwrap();
                        return networks_e
                            .lock()
                            .unwrap()
                            .get(key)
                            .cloned()
                            .ok_or_else(|| CandidateError::new("engine_not_found", "not found"));
                    }
                    if method == Method::POST && path == "/v1.53/networks/create" {
                        let body = body.unwrap();
                        let name = body["Name"].as_str().unwrap().to_owned();
                        let inspected = json!({
                            "Id": net_id_e,
                            "Name": name,
                            "Driver": "bridge",
                            "Internal": false,
                            "Labels": body["Labels"],
                        });
                        let mut map = networks_e.lock().unwrap();
                        map.insert(net_id_e.clone(), inspected.clone());
                        map.insert(name, inspected);
                        return Ok(json!({ "Id": net_id_e }));
                    }
                    if method == Method::DELETE && path == format!("/v1.53/networks/{net_id_e}") {
                        networks_e.lock().unwrap().clear();
                        deleted_nets_e.lock().unwrap().push(net_id_e.clone());
                        return Ok(Value::Null);
                    }
                    if method == Method::GET && path.starts_with("/v1.53/containers/") {
                        return Err(CandidateError::new("engine_not_found", "not found"));
                    }
                    panic!("unexpected engine call {method} {path}");
                },
                move |script, args, _input| {
                    if script == STORAGE_BARRIER {
                        return Ok(STORAGE_BARRIER_DONE.into());
                    }
                    if !script.contains("probe-storage-ready") {
                        return Ok(String::new());
                    }
                    let action = args[0].to_owned();
                    probe_actions_g.lock().unwrap().push(action.clone());
                    if action == "create" {
                        Err(CandidateError::new(
                            "graph_probe_storage",
                            "probe create failed",
                        ))
                    } else {
                        Ok("probe-storage-ready\n".into())
                    }
                },
                || {
                    let engine = Engine::connect(&f.candidate).unwrap();
                    let mut session = make_wave_session(&f, engine, &["web"]);
                    session.configs.get_mut("web").unwrap()["HostConfig"]["Mounts"] = json!([]);
                    session
                        .receipt
                        .resources
                        .insert("network:default".into(), make_network(&f.run));
                    session
                        .receipt
                        .probes
                        .insert("web".into(), make_probe(&probe_binary));
                    session.save().unwrap();

                    let mut created_volumes = BTreeSet::new();
                    let err = session
                        .create_storage_resources_with_preallocate(
                            &["network:default".into()],
                            false,
                            &mut created_volumes,
                            true,
                        )
                        .unwrap_err();
                    assert_eq!(err.code, "graph_probe_storage");
                    session.retain_failed_receipt().unwrap();
                    let persisted: Receipt =
                        serde_json::from_slice(&fs::read(f.root.join("state.json")).unwrap())
                            .unwrap();
                    assert_eq!(persisted.resources["network:default"].phase, "created");
                    assert_eq!(
                        persisted.resources["network:default"].id.as_deref(),
                        Some(net_id.as_str())
                    );
                    assert_eq!(persisted.probes["web"].phase, "allocation-intent");
                    drop(session);

                    let cleanup_engine = Engine::connect_cleanup(&f.candidate).unwrap();
                    let cleaned =
                        cleanup_owned(&f.candidate, &cleanup_engine, persisted, &f.root, false)
                            .unwrap();
                    assert_eq!(cleaned.probes["web"].phase, "retired");
                    assert_eq!(*deleted_nets.lock().unwrap(), vec![net_id]);
                    assert_eq!(
                        *probe_actions.lock().unwrap(),
                        vec!["create".to_owned(), "remove".to_owned()]
                    );
                },
            );
        }
    }

    #[test]
    fn stage_bound_verified_enforces_service_single_exec_and_rolls_back_on_failure() {
        let f = PortableFixture::new();
        type ExecCallLog = Vec<(String, Vec<String>, bool)>;
        let calls: Arc<Mutex<ExecCallLog>> = Arc::new(Mutex::new(Vec::new()));
        let fail_stage = Arc::new(AtomicBool::new(false));
        let calls_g = Arc::clone(&calls);
        let fail_stage_g = Arc::clone(&fail_stage);

        with_concurrent_provider(
            &f.candidate,
            move |method, path, _body| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET && path.starts_with("/v1.53/containers/") {
                    return Err(CandidateError::new("engine_not_found", "not found"));
                }
                panic!("unexpected engine call {method} {path}");
            },
            move |script, args, input| {
                calls_g.lock().unwrap().push((
                    script.to_owned(),
                    args.iter().map(|a| (*a).to_owned()).collect(),
                    input.is_some(),
                ));
                if script.contains("environment-staged-verified-v1") {
                    if fail_stage_g.load(Ordering::SeqCst) {
                        Err(CandidateError::new(
                            "guest_exec_failed",
                            "simulated capacity or verification failure",
                        ))
                    } else {
                        Ok("environment-staged-verified-v1\n".into())
                    }
                } else if script.contains("environment-removed-v1") {
                    Ok("environment-removed-v1\n".into())
                } else {
                    panic!("unexpected guest script: {script}");
                }
            },
            || {
                let engine = Engine::connect(&f.candidate).unwrap();
                let values = BTreeMap::from([("APP_ENV".into(), "test".into())]);
                let binding = Some(super::super::environment_recovery::GraphBinding {
                    run: f.run.clone(),
                    container: format!("hkg-{}-container-0", f.run),
                });

                // 1. Service mismatch refuses before any guest exec or intent record.
                let mismatch = super::super::environment::PendingEnvironment::new(
                    "web",
                    &values,
                    Duration::from_secs(60),
                )
                .unwrap()
                .stage_bound_verified(engine.guest(), "other", binding.clone());
                assert_eq!(mismatch.err().unwrap().code, "environment_service");
                assert!(calls.lock().unwrap().is_empty());
                assert!(
                    super::super::environment_recovery::recorded_slots(&f.candidate)
                        .unwrap()
                        .is_empty()
                );

                // 2. Happy path stages and verifies in 1 single guest exec.
                let (lease, path) = super::super::environment::PendingEnvironment::new(
                    "web",
                    &values,
                    Duration::from_secs(60),
                )
                .unwrap()
                .stage_bound_verified(engine.guest(), "web", binding.clone())
                .unwrap();
                assert_eq!(path, format!("/run/{}/values.json", lease.slot));
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 1);
                    assert!(log[0].0.contains("environment-staged-verified-v1"));
                    assert!(log[0].2, "staging exec must supply payload stdin");
                }
                assert_eq!(
                    super::super::environment_recovery::recorded_slots(&f.candidate)
                        .unwrap()
                        .len(),
                    1
                );
                lease.remove_with_guest(engine.guest()).unwrap();

                // 3. Failure inside STAGE_AND_VERIFY runs rollback removal (RETIRE) and
                //    retains the immutable intent record for audit/compaction.
                calls.lock().unwrap().clear();
                fail_stage.store(true, Ordering::SeqCst);
                let failed = super::super::environment::PendingEnvironment::new(
                    "web",
                    &values,
                    Duration::from_secs(60),
                )
                .unwrap()
                .stage_bound_verified(engine.guest(), "web", binding);
                assert_eq!(failed.err().unwrap().code, "environment_stage_uncertain");
                {
                    let log = calls.lock().unwrap();
                    assert_eq!(log.len(), 2);
                    assert!(log[0].0.contains("environment-staged-verified-v1"));
                    assert!(log[1].0.contains("environment-removed-v1"));
                }
                assert_eq!(
                    super::super::environment_recovery::recorded_slots(&f.candidate)
                        .unwrap()
                        .len(),
                    2
                );
            },
        );
    }

    #[test]
    fn shutdown_disarm_spawn_failure_settles_inflight_sibling_and_blocks_stop() {
        let f = PortableFixture::new();
        let id_a = "3".repeat(64);
        let id_b = "4".repeat(64);
        let mut receipt = base_receipt(&f, "ready-observed");
        let res_a = container_resource(
            &f.run,
            "a",
            Some(&id_a),
            "started",
            Some(RestartPolicy::Always),
        );
        let res_b = container_resource(
            &f.run,
            "b",
            Some(&id_b),
            "started",
            Some(RestartPolicy::Always),
        );
        receipt
            .resources
            .insert("container:a".into(), res_a.clone());
        receipt
            .resources
            .insert("container:b".into(), res_b.clone());
        state::write(&f.root.join("state.json"), &receipt).unwrap();

        let state_map: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(HashMap::from([
            (
                id_a.clone(),
                inspected_container(&receipt, &res_a, &id_a, "running", true, false, "always"),
            ),
            (
                id_b.clone(),
                inspected_container(&receipt, &res_b, &id_b, "running", true, false, "always"),
            ),
        ])));
        let a_disarm_settled = Arc::new(AtomicBool::new(false));
        let stop_calls = Arc::new(AtomicUsize::new(0));

        let map_e = Arc::clone(&state_map);
        let settled_e = Arc::clone(&a_disarm_settled);
        let stops_e = Arc::clone(&stop_calls);
        let id_a_e = id_a.clone();

        with_concurrent_provider(
            &f.candidate,
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET
                    && path.starts_with("/v1.53/containers/")
                    && path.ends_with("/json")
                {
                    let target = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .strip_suffix("/json")
                        .unwrap();
                    return Ok(map_e.lock().unwrap()[target].clone());
                }
                if method == Method::POST
                    && path.starts_with("/v1.53/containers/")
                    && path.ends_with("/update")
                {
                    let target = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .strip_suffix("/update")
                        .unwrap();
                    if target == id_a_e {
                        std::thread::sleep(Duration::from_millis(60));
                    }
                    let mut map = map_e.lock().unwrap();
                    map.get_mut(target).unwrap()["HostConfig"]["RestartPolicy"]["Name"] = json!("");
                    if target == id_a_e {
                        settled_e.store(true, Ordering::SeqCst);
                    }
                    return Ok(json!({"Warnings": []}));
                }
                if method == Method::POST && path.contains("/stop") {
                    stops_e.fetch_add(1, Ordering::SeqCst);
                    let target = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .split("/stop")
                        .next()
                        .unwrap();
                    let mut map = map_e.lock().unwrap();
                    let c = map.get_mut(target).unwrap();
                    c["State"]["Status"] = json!("exited");
                    c["State"]["Running"] = json!(false);
                    c["State"]["Pid"] = json!(0);
                    return Ok(Value::Null);
                }
                panic!("unexpected {method} {path}");
            },
            |_, _, _| Ok(String::new()),
            || {
                let engine = Engine::connect_cleanup(&f.candidate).unwrap();
                let mut r1 = receipt.clone();
                let err = with_scoped_spawn_failure_at("shutdown_disarm", 1, || {
                    shutdown::stop_owned(&engine, &mut r1, &f.root, &|| Ok(())).unwrap_err()
                });
                assert_eq!(err.code, "graph_shutdown_refused");
                assert!(
                    err.message.contains("spawn failed"),
                    "expected disarm spawn failure, got: {}",
                    err.message
                );
                // First sibling's in-flight disarm MUST have settled before return,
                // and ZERO stop requests may be issued while disarm is incomplete.
                assert!(
                    a_disarm_settled.load(Ordering::SeqCst),
                    "in-flight first disarm worker must settle before stop_owned returns"
                );
                assert_eq!(
                    stop_calls.load(Ordering::SeqCst),
                    0,
                    "stop must not run when disarm batch had a spawn failure"
                );

                // Retrying stop_owned sees sibling A already disarmed (idempotent),
                // disarms sibling B, and completes stop cleanly.
                shutdown::stop_owned(&engine, &mut r1, &f.root, &|| Ok(())).unwrap();
                assert_eq!(stop_calls.load(Ordering::SeqCst), 2);
            },
        );
    }

    // -------------------------------------------------------------------------
    // Round 2 Finding 2: CHECK_PUBLISHED must fail explicitly on symlinked probe
    // directory or binary under POSIX `sh -eu` before restart mutates state.json.
    // -------------------------------------------------------------------------

    #[test]
    fn probe_check_published_refuses_symlinked_storage_dir_before_restart_mutates_receipt() {
        use sha2::{Digest, Sha256};
        use std::path::Path;
        use std::process::Command;

        #[cfg(feature = "native-http-probe")]
        fn project_options(dir: &Path) -> PlanOptions<'_> {
            PlanOptions {
                branch: None,
                project: dir,
                compose_file: Path::new("compose.yaml"),
                profiles: &[],
            }
        }

        let dir = tests::Fixture::new();
        let real_root = dir.0.join("real-probe-root");
        fs::create_dir(&real_root).unwrap();
        fs::set_permissions(&real_root, fs::Permissions::from_mode(0o755)).unwrap();

        let payload = b"#!/bin/sh\nexit 0\n";
        let hash = format!("{:x}", crate::Hex(Sha256::digest(payload)));
        let real_bin = real_root.join(&hash);
        fs::write(&real_bin, payload).unwrap();
        fs::set_permissions(&real_bin, fs::Permissions::from_mode(0o555)).unwrap();

        let linked_root = dir.0.join("linked-probe-root");
        std::os::unix::fs::symlink(&real_root, &linked_root).unwrap();

        let real_root_with_linked_bin = dir.0.join("real-root-linked-bin");
        fs::create_dir(&real_root_with_linked_bin).unwrap();
        fs::set_permissions(
            &real_root_with_linked_bin,
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::os::unix::fs::symlink(&real_bin, real_root_with_linked_bin.join(&hash)).unwrap();

        // Portable shim for GNU `stat -c` and `sha256sum` so we execute the exact
        // `probes::CHECK_PUBLISHED` POSIX shell script on both macOS and Linux.
        let shim_bin = dir.0.join("shim-bin");
        fs::create_dir(&shim_bin).unwrap();
        let stat_shim = shim_bin.join("stat");
        fs::write(
            &stat_shim,
            "#!/bin/sh\nif [ \"$1\" = \"-c\" ]; then\n  case \"$2\" in\n    %u:%g:%a) printf '0:0:755\\n' ;;\n    %u:%g:%a:%h) printf '0:0:555:1\\n' ;;\n    *) exit 1 ;;\n  esac\n  exit 0\nfi\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&stat_shim, fs::Permissions::from_mode(0o755)).unwrap();
        let sha_shim = shim_bin.join("sha256sum");
        fs::write(
            &sha_shim,
            format!("#!/bin/sh\nprintf '{hash}  %s\\n' \"$1\"\n"),
        )
        .unwrap();
        fs::set_permissions(&sha_shim, fs::Permissions::from_mode(0o755)).unwrap();

        let run_check = |probe_root: &Path| -> std::process::Output {
            let script = probes::CHECK_PUBLISHED.replace(
                "root=/storage/hack-native-http-probe",
                &format!("root={}", probe_root.display()),
            );
            let path_env = format!(
                "{}:{}",
                shim_bin.display(),
                std::env::var("PATH").unwrap_or_default()
            );
            Command::new("/bin/sh")
                .args(["-eu", "-c", &script, "sh", &hash])
                .env("PATH", path_env)
                .output()
                .unwrap()
        };

        // Control: genuine non-symlink directory + genuine non-symlink file -> `present`.
        let valid_out = run_check(&real_root);
        assert!(
            valid_out.status.success(),
            "control real dir failed: stderr={}",
            String::from_utf8_lossy(&valid_out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&valid_out.stdout), "present\n");

        // Regression 1: symlinked storage directory containing genuine bytes MUST fail
        // explicitly and MUST NOT print `present`.
        let symlink_dir_out = run_check(&linked_root);
        assert!(
            !symlink_dir_out.status.success(),
            "symlinked probe directory must fail CHECK_PUBLISHED under sh -eu"
        );
        assert_eq!(
            String::from_utf8_lossy(&symlink_dir_out.stdout),
            "",
            "symlinked probe directory must not print present"
        );

        // Regression 2: symlinked probe binary inside a real directory MUST fail explicitly.
        let symlink_bin_out = run_check(&real_root_with_linked_bin);
        assert!(
            !symlink_bin_out.status.success(),
            "symlinked probe binary must fail CHECK_PUBLISHED under sh -eu"
        );
        assert_eq!(String::from_utf8_lossy(&symlink_bin_out.stdout), "");

        // End-to-end check: `probes::ensure_published` wired to the real guest
        // `CHECK_PUBLISHED` script refuses symlinked probe storage BEFORE any
        // restart receipt write mutates `state.json`.
        let f = PortableFixture::new();
        let container_id = "5".repeat(64);
        let mut receipt = base_receipt(&f, "ready-observed");
        receipt.resources.insert(
            "container:web".into(),
            container_resource(&f.run, "web", Some(&container_id), "started", None),
        );
        receipt.probes.insert(
            "web".into(),
            probes::Probe {
                config: HttpProbe {
                    port: 3000,
                    path: "/".into(),
                    interval_ms: 100,
                    timeout_ms: 50,
                    retries: 3,
                    start_period_ms: 0,
                    start_interval_ms: None,
                    policy: None,
                },
                allocation: "a".repeat(32),
                generation: "c".repeat(32),
                binary: format!("/storage/hack-native-http-probe/{hash}"),
                uid: 1001,
                gid: 1001,
                exec_id: Some("d".repeat(64)),
                started_ms: 1,
                phase: "running".into(),
                start_interval_argv: false,
            },
        );
        state::write(&f.root.join("state.json"), &receipt).unwrap();
        let receipt_bytes_before = fs::read(f.root.join("state.json")).unwrap();

        for bad_root in [&linked_root, &real_root_with_linked_bin] {
            let bad_root_e = bad_root.clone();
            let shim_bin_e = shim_bin.clone();
            with_concurrent_provider(
                &f.candidate,
                |method, path, _| {
                    if method == Method::GET && path == "/version" {
                        return Ok(version_json());
                    }
                    panic!("unexpected {method} {path}");
                },
                move |script, args, _| {
                    if script == probes::CHECK_PUBLISHED {
                        let rewritten = script.replace(
                            "root=/storage/hack-native-http-probe",
                            &format!("root={}", bad_root_e.display()),
                        );
                        let path_env = format!(
                            "{}:{}",
                            shim_bin_e.display(),
                            std::env::var("PATH").unwrap_or_default()
                        );
                        let out = Command::new("/bin/sh")
                            .args(["-eu", "-c", &rewritten, "sh", args[0]])
                            .env("PATH", path_env)
                            .output()
                            .unwrap();
                        if !out.status.success() {
                            return Err(CandidateError::new(
                                "provider_exec",
                                "guest probe check script exited non-zero",
                            ));
                        }
                        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
                    }
                    panic!("unexpected guest execute");
                },
                || {
                    let engine = Engine::connect(&f.candidate).unwrap();
                    let err = probes::ensure_published(&engine, &receipt.probes).unwrap_err();
                    assert_eq!(err.code, "provider_exec");
                    assert_eq!(
                        fs::read(f.root.join("state.json")).unwrap(),
                        receipt_bytes_before,
                        "symlinked probe storage must refuse before mutating state.json"
                    );
                },
            );
        }

        #[cfg(feature = "native-http-probe")]
        {
            let f_restart = PortableFixture::new();
            let proj = tests::Fixture::new();
            let image = format!("sha256:{}", "c".repeat(64));
            let compose = json!({
                "services": {
                    "web": {
                        "image": image,
                        "command": ["sh", "-c", "sleep 1"],
                        "network_mode": "none",
                        "user": "1001:1001",
                        "healthcheck": {
                            "x-hack-http": {
                                "port": 3000,
                                "path": "/",
                                "interval_ms": 100,
                                "timeout_ms": 50,
                                "retries": 3,
                                "start_period_ms": 0
                            }
                        }
                    }
                }
            });
            fs::write(
                proj.0.join("compose.yaml"),
                serde_json::to_vec(&compose).unwrap(),
            )
            .unwrap();
            let review = project::plan(&f_restart.candidate, project_options(&proj.0)).unwrap();
            let goals = BTreeMap::from([("web".into(), Condition::Healthy)]);
            let public = BTreeMap::new();
            let inputs = project::inputs::compile(
                &f_restart.candidate,
                project_options(&proj.0),
                &review.plan_id,
                &public,
            )
            .unwrap();
            let prepared =
                config::prepare(inputs, &goals, &f_restart.run, &f_restart.owner.token, None)
                    .unwrap();
            let web_host_config = prepared.configs["web"]["HostConfig"].clone();
            let mut restart_receipt = Receipt {
                started_from: None,
                extending: BTreeSet::new(),
                sleep_pending: BTreeSet::new(),
                wake_pending: BTreeSet::new(),
                startup_failure: None,
                normalized_input: None,
                input_plan_id: None,
                relay_startup: None,
                relay_cleanup: None,
                probes: BTreeMap::from([(
                    "web".into(),
                    probes::Probe {
                        config: HttpProbe {
                            port: 3000,
                            path: "/".into(),
                            interval_ms: 100,
                            timeout_ms: 50,
                            retries: 3,
                            start_period_ms: 0,
                            start_interval_ms: None,
                            policy: None,
                        },
                        allocation: "a".repeat(32),
                        generation: "c".repeat(32),
                        binary: format!("/storage/hack-native-http-probe/{hash}"),
                        uid: 1001,
                        gid: 1001,
                        exec_id: Some("d".repeat(64)),
                        started_ms: 1,
                        phase: "running".into(),
                        start_interval_argv: false,
                    },
                )]),
                version: 1,
                run: f_restart.run.clone(),
                owner: f_restart.owner.token.clone(),
                namespace: prepared.namespace,
                plan_id: prepared.plan_id,
                phase: "ready-observed".into(),
                environment_attached: false,
                initializer_cache_release: BTreeMap::new(),
                source: None,
                readiness: goals.clone(),
                resources: prepared.resources,
            };
            let web_res = restart_receipt.resources.get_mut("container:web").unwrap();
            web_res.id = Some(container_id.clone());
            web_res.phase = "started".into();
            let web_res_snapshot = web_res.clone();
            state::write(&f_restart.root.join("state.json"), &restart_receipt).unwrap();
            let restart_bytes_before = fs::read(f_restart.root.join("state.json")).unwrap();

            let receipt_e = restart_receipt.clone();
            let id_e = container_id.clone();
            let linked_root_e = linked_root.clone();
            let shim_bin_e = shim_bin.clone();

            with_concurrent_provider(
                &f_restart.candidate,
                move |method, path, _| {
                    if method == Method::GET && path == "/version" {
                        return Ok(version_json());
                    }
                    if method == Method::GET && path.starts_with("/v1.53/containers/json") {
                        return Ok(json!([]));
                    }
                    if method == Method::GET
                        && path == format!("/v1.53/images/sha256:{}/json", "c".repeat(64))
                    {
                        return Ok(json!({
                            "Id": format!("sha256:{}", "c".repeat(64)),
                            "Os": "linux",
                            "Architecture": "arm64",
                            "Config": {"Env": [], "Volumes": null}
                        }));
                    }
                    if method == Method::GET && path == format!("/v1.53/containers/{id_e}/json") {
                        let mut c = inspected_container(
                            &receipt_e,
                            &web_res_snapshot,
                            &id_e,
                            "exited",
                            false,
                            false,
                            "",
                        );
                        c["HostConfig"] = web_host_config.clone();
                        return Ok(c);
                    }
                    panic!("unexpected {method} {path}");
                },
                move |script, args, _| {
                    if script == probes::CHECK_PUBLISHED {
                        let rewritten = script.replace(
                            "root=/storage/hack-native-http-probe",
                            &format!("root={}", linked_root_e.display()),
                        );
                        let path_env = format!(
                            "{}:{}",
                            shim_bin_e.display(),
                            std::env::var("PATH").unwrap_or_default()
                        );
                        let out = Command::new("/bin/sh")
                            .args(["-eu", "-c", &rewritten, "sh", args[0]])
                            .env("PATH", path_env)
                            .output()
                            .unwrap();
                        if !out.status.success() {
                            return Err(CandidateError::new(
                                "provider_exec",
                                "guest probe check script exited non-zero",
                            ));
                        }
                        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
                    }
                    panic!("unexpected guest execute");
                },
                || {
                    let err = restart(
                        &f_restart.candidate,
                        RunOptions {
                            live_source: false,
                            shared_source: false,
                            release_initializer_cache: BTreeSet::new(),
                            routing_enrolled: false,
                            loopback_ports: false,
                            project: project_options(&proj.0),
                            expected_plan: &review.plan_id,
                            source_revision: None,
                            non_secret_values: &public,
                            readiness: &goals,
                            run_id: &f_restart.run,
                            timeout: Duration::from_secs(30),
                        },
                    )
                    .unwrap_err();
                    assert_eq!(err.code, "provider_exec");
                    assert_eq!(
                        fs::read(f_restart.root.join("state.json")).unwrap(),
                        restart_bytes_before,
                        "restart must refuse symlinked probe storage BEFORE mutating state.json"
                    );
                },
            );
        }
    }

    // -------------------------------------------------------------------------
    // Round 2 Finding 4: Outer `graph::run` and `graph::restart` error paths
    // must preserve the original durability error when `state.pending` already
    // exists on disk and retain `state.pending` untouched for recovery.
    // -------------------------------------------------------------------------

    #[test]
    fn graph_run_and_restart_preserve_first_durability_error_and_retain_pending_journal() {
        use std::path::Path;

        fn project_options(dir: &Path) -> PlanOptions<'_> {
            PlanOptions {
                branch: None,
                project: dir,
                compose_file: Path::new("compose.yaml"),
                profiles: &[],
            }
        }

        let f = PortableFixture::new();
        fs::remove_dir(&f.root).unwrap();
        let proj = tests::Fixture::new();
        let digest = format!("sha256:{}", "c".repeat(64));
        let image = digest.clone();
        let compose = json!({
            "services": {
                "a": {
                    "image": image,
                    "command": ["sh", "-c", "sleep 1"],
                    "network_mode": "none"
                },
                "b": {
                    "image": image,
                    "command": ["sh", "-c", "sleep 1"],
                    "network_mode": "none"
                }
            }
        });
        fs::write(
            proj.0.join("compose.yaml"),
            serde_json::to_vec(&compose).unwrap(),
        )
        .unwrap();
        let review = project::plan(&f.candidate, project_options(&proj.0)).unwrap();
        let goals = BTreeMap::from([
            ("a".into(), Condition::Started),
            ("b".into(), Condition::Started),
        ]);
        let public = BTreeMap::new();

        // Part A: normal `graph::run` entry point with a fresh run ID.
        // Sibling A succeeds create while sibling B fails create, triggering the
        // partial-create receipt write in `start_wave`. We inject an EIO error
        // right after `state.pending` is created and written on disk.
        let run_id = probes::token().unwrap();
        let run_root = directory(&f.candidate, &run_id).unwrap();
        let id_a = "6".repeat(64);
        let created_a: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let created_a_e = Arc::clone(&created_a);
        let id_a_e = id_a.clone();
        let digest_e = digest.clone();

        with_concurrent_provider(
            &f.candidate,
            move |method, path, body| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET && path.starts_with("/v1.53/containers/json") {
                    return Ok(json!([]));
                }
                if method == Method::GET && path == format!("/v1.53/images/{digest_e}/json") {
                    return Ok(json!({
                        "Id": digest_e,
                        "Os": "linux",
                        "Architecture": "arm64",
                        "Config": {"Env": [], "Volumes": null}
                    }));
                }
                if method == Method::GET
                    && path.starts_with("/v1.53/containers/")
                    && path.ends_with("/json")
                {
                    let target = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .strip_suffix("/json")
                        .unwrap();
                    if let Some(ref c) = *created_a_e.lock().unwrap()
                        && (target == id_a_e || c["Name"].as_str() == Some(&format!("/{target}")))
                    {
                        return Ok(c.clone());
                    }
                    return Err(CandidateError::new("engine_not_found", "absent"));
                }
                if method == Method::POST && path.starts_with("/v1.53/containers/create?name=") {
                    let name = path.strip_prefix("/v1.53/containers/create?name=").unwrap();
                    let body = body.unwrap();
                    if body["Labels"]["io.hack-local.resource"].as_str() == Some("a") {
                        let mut config = body.clone();
                        if let Some(obj) = config.as_object_mut() {
                            obj.remove("HostConfig");
                            obj.remove("NetworkingConfig");
                        }
                        let inspected = json!({
                            "Id": id_a_e,
                            "Name": format!("/{name}"),
                            "Image": body["Image"],
                            "Config": config,
                            "HostConfig": body["HostConfig"],
                            "State": {
                                "Status": "created",
                                "Running": false,
                                "Paused": false,
                                "Restarting": false,
                                "Dead": false,
                                "OOMKilled": false,
                                "Pid": 0,
                                "ExitCode": 0
                            }
                        });
                        *created_a_e.lock().unwrap() = Some(inspected);
                        return Ok(json!({"Id": id_a_e}));
                    }
                    return Err(CandidateError::new(
                        "engine_transport",
                        "simulated sibling b create failure",
                    ));
                }
                panic!("unexpected {method} {path}");
            },
            |_, _, _| Ok(String::new()),
            || {
                let err = state::with_pending_write_failure(
                    run_root.join("state.pending"),
                    format!("\"id\": \"{id_a}\""),
                    CandidateError::new(
                        "injected_fsync_eio",
                        "simulated fsync failure after state.pending creation",
                    ),
                    || {
                        run(
                            &f.candidate,
                            RunOptions {
                                live_source: false,
                                shared_source: false,
                                release_initializer_cache: BTreeSet::new(),
                                routing_enrolled: false,
                                loopback_ports: false,
                                project: project_options(&proj.0),
                                expected_plan: &review.plan_id,
                                source_revision: None,
                                non_secret_values: &public,
                                readiness: &goals,
                                run_id: &run_id,
                                timeout: Duration::from_secs(30),
                            },
                        )
                        .unwrap_err()
                    },
                );
                assert_eq!(
                    err.code, "injected_fsync_eio",
                    "outer graph::run must preserve the first durability error, not mask it with AlreadyExists: {err:?}"
                );
                assert_eq!(
                    err.message,
                    "simulated fsync failure after state.pending creation"
                );
                assert!(
                    run_root.join("state.pending").exists(),
                    "state.pending must remain retained on disk for journal reconciliation"
                );
                let persisted: Receipt =
                    serde_json::from_slice(&fs::read(run_root.join("state.json")).unwrap())
                        .unwrap();
                assert_ne!(
                    persisted.phase, "failed-retained",
                    "state.json must not be overwritten while state.pending is retained"
                );
                // Cleanup must refuse while state.pending is retained.
                let cleanup_engine = Engine::connect_cleanup(&f.candidate).unwrap();
                let cleanup_err =
                    cleanup_owned(&f.candidate, &cleanup_engine, persisted, &run_root, false)
                        .unwrap_err();
                assert_eq!(cleanup_err.code, "graph_journal_uncertain");
            },
        );

        // Part B: normal `graph::restart` entry point preserves the first durability
        // error and retains `state.pending` when a post-pending write fails mid-restart.
        let f_restart = PortableFixture::new();
        let review_r = project::plan(&f_restart.candidate, project_options(&proj.0)).unwrap();
        let restart_run_id = f_restart.run.clone();
        let restart_root = f_restart.root.clone();
        let inputs = project::inputs::compile(
            &f_restart.candidate,
            project_options(&proj.0),
            &review_r.plan_id,
            &public,
        )
        .unwrap();
        let prepared = config::prepare(
            inputs,
            &goals,
            &restart_run_id,
            &f_restart.owner.token,
            None,
        )
        .unwrap();
        let host_config_a = prepared.configs["a"]["HostConfig"].clone();
        let host_config_b = prepared.configs["b"]["HostConfig"].clone();
        let mut restart_receipt = Receipt {
            started_from: None,
            extending: BTreeSet::new(),
            sleep_pending: BTreeSet::new(),
            wake_pending: BTreeSet::new(),
            startup_failure: None,
            normalized_input: None,
            input_plan_id: None,
            relay_startup: None,
            relay_cleanup: None,
            probes: BTreeMap::new(),
            version: 1,
            run: restart_run_id.clone(),
            owner: f_restart.owner.token.clone(),
            namespace: prepared.namespace,
            plan_id: prepared.plan_id,
            phase: "ready-observed".into(),
            environment_attached: false,
            initializer_cache_release: BTreeMap::new(),
            source: None,
            readiness: goals.clone(),
            resources: prepared.resources,
        };
        let r_id_a = "7".repeat(64);
        let r_id_b = "8".repeat(64);
        restart_receipt.resources.get_mut("container:a").unwrap().id = Some(r_id_a.clone());
        restart_receipt
            .resources
            .get_mut("container:a")
            .unwrap()
            .phase = "started".into();
        restart_receipt.resources.get_mut("container:b").unwrap().id = Some(r_id_b.clone());
        restart_receipt
            .resources
            .get_mut("container:b")
            .unwrap()
            .phase = "started".into();
        state::write(&restart_root.join("state.json"), &restart_receipt).unwrap();

        let res_a = restart_receipt.resources["container:a"].clone();
        let res_b = restart_receipt.resources["container:b"].clone();
        let r_receipt_e = restart_receipt.clone();
        let r_id_a_e = r_id_a.clone();
        let r_id_b_e = r_id_b.clone();
        let digest_r = digest.clone();

        with_concurrent_provider(
            &f_restart.candidate,
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET && path.starts_with("/v1.53/containers/json") {
                    return Ok(json!([]));
                }
                if method == Method::GET && path == format!("/v1.53/images/{digest_r}/json") {
                    return Ok(json!({
                        "Id": digest_r,
                        "Os": "linux",
                        "Architecture": "arm64",
                        "Config": {"Env": [], "Volumes": null}
                    }));
                }
                if method == Method::GET && path == format!("/v1.53/containers/{r_id_a_e}/json") {
                    let mut c = inspected_container(
                        &r_receipt_e,
                        &res_a,
                        &r_id_a_e,
                        "exited",
                        false,
                        false,
                        "",
                    );
                    c["HostConfig"] = host_config_a.clone();
                    return Ok(c);
                }
                if method == Method::GET && path == format!("/v1.53/containers/{r_id_b_e}/json") {
                    let mut c = inspected_container(
                        &r_receipt_e,
                        &res_b,
                        &r_id_b_e,
                        "exited",
                        false,
                        false,
                        "",
                    );
                    c["HostConfig"] = host_config_b.clone();
                    return Ok(c);
                }
                panic!("unexpected {method} {path}");
            },
            |_, _, _| Ok(String::new()),
            || {
                let err = state::with_pending_write_failure(
                    restart_root.join("state.pending"),
                    "\"phase\": \"start-intent\"",
                    CandidateError::new(
                        "injected_restart_fsync_eio",
                        "simulated restart fsync failure after state.pending creation",
                    ),
                    || {
                        restart(
                            &f_restart.candidate,
                            RunOptions {
                                live_source: false,
                                shared_source: false,
                                release_initializer_cache: BTreeSet::new(),
                                routing_enrolled: false,
                                loopback_ports: false,
                                project: project_options(&proj.0),
                                expected_plan: &review_r.plan_id,
                                source_revision: None,
                                non_secret_values: &public,
                                readiness: &goals,
                                run_id: &restart_run_id,
                                timeout: Duration::from_secs(30),
                            },
                        )
                        .unwrap_err()
                    },
                );
                assert_eq!(
                    err.code, "injected_restart_fsync_eio",
                    "outer graph::restart must preserve the first durability error, not mask it with AlreadyExists: {err:?}"
                );
                assert!(restart_root.join("state.pending").exists());
                let persisted: Receipt =
                    serde_json::from_slice(&fs::read(restart_root.join("state.json")).unwrap())
                        .unwrap();
                assert_ne!(persisted.phase, "failed-retained");
            },
        );
    }

    #[test]
    fn cleanup_delete_404_after_terminal_observation_independently_proves_absence() {
        // Case 1: container disappears between stop terminal observation and DELETE (404).
        // Terminal-ID reuse skips redundant pre-DELETE inspect, independent post-404 inspect
        // proves absence, and cleanup commits cleanly.
        let f = PortableFixture::new();
        let id_a = "1".repeat(64);
        let id_b = "2".repeat(64);
        let mut receipt = base_receipt(&f, "running");
        let res_a = container_resource(&f.run, "a", Some(&id_a), "running", None);
        let res_b = container_resource(&f.run, "b", Some(&id_b), "running", None);
        receipt
            .resources
            .insert("container:a".into(), res_a.clone());
        receipt
            .resources
            .insert("container:b".into(), res_b.clone());
        state::write(&f.root.join("state.json"), &receipt).unwrap();

        let containers: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(HashMap::from([
            (
                id_a.clone(),
                inspected_container(&receipt, &res_a, &id_a, "exited", false, false, ""),
            ),
            (
                id_b.clone(),
                inspected_container(&receipt, &res_b, &id_b, "exited", false, false, ""),
            ),
        ])));
        let delete_started = Arc::new(AtomicBool::new(false));
        let pre_delete_a_inspects = Arc::new(AtomicUsize::new(0));
        let pre_delete_b_inspects = Arc::new(AtomicUsize::new(0));
        let cleanup_inspect_calls = Arc::new(AtomicUsize::new(0));
        let cleanup_remove_calls = Arc::new(AtomicUsize::new(0));
        let delete_404_issued = Arc::new(AtomicBool::new(false));
        let post_404_inspects = Arc::new(AtomicUsize::new(0));
        let containers_e = Arc::clone(&containers);
        let delete_started_e = Arc::clone(&delete_started);
        let pre_a_e = Arc::clone(&pre_delete_a_inspects);
        let pre_b_e = Arc::clone(&pre_delete_b_inspects);
        let cleanup_inspect_e = Arc::clone(&cleanup_inspect_calls);
        let cleanup_remove_e = Arc::clone(&cleanup_remove_calls);
        let delete_404_e = Arc::clone(&delete_404_issued);
        let post_404_e = Arc::clone(&post_404_inspects);
        let id_a_e = id_a.clone();
        let id_b_e = id_b.clone();

        with_concurrent_provider(
            &f.candidate,
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET
                    && path.starts_with("/v1.53/containers/")
                    && path.ends_with("/json")
                {
                    if std::thread::current().name() == Some("cleanup_inspect") {
                        cleanup_inspect_e.fetch_add(1, Ordering::SeqCst);
                    }
                    let target = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .strip_suffix("/json")
                        .unwrap();
                    if !delete_started_e.load(Ordering::SeqCst) {
                        if target == id_a_e || target == res_a.name {
                            pre_a_e.fetch_add(1, Ordering::SeqCst);
                        } else if target == id_b_e || target == res_b.name {
                            pre_b_e.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    if delete_404_e.load(Ordering::SeqCst)
                        && (target == id_a_e || target == res_a.name)
                    {
                        post_404_e.fetch_add(1, Ordering::SeqCst);
                    }
                    let map = containers_e.lock().unwrap();
                    if let Some(v) = map.get(target) {
                        return Ok(v.clone());
                    }
                    if let Some(v) = map
                        .values()
                        .find(|v| v["Name"].as_str() == Some(&format!("/{target}")))
                    {
                        return Ok(v.clone());
                    }
                    return Err(CandidateError::new("engine_not_found", "not found"));
                }
                if method == Method::DELETE && path == format!("/v1.53/containers/{id_a_e}?v=true")
                {
                    if std::thread::current().name() == Some("cleanup_remove") {
                        cleanup_remove_e.fetch_add(1, Ordering::SeqCst);
                    }
                    // Container vanished between stop terminal and DELETE.
                    delete_started_e.store(true, Ordering::SeqCst);
                    containers_e.lock().unwrap().remove(&id_a_e);
                    delete_404_e.store(true, Ordering::SeqCst);
                    return Err(CandidateError::new("engine_not_found", "already gone"));
                }
                if method == Method::DELETE && path == format!("/v1.53/containers/{id_b_e}?v=true")
                {
                    if std::thread::current().name() == Some("cleanup_remove") {
                        cleanup_remove_e.fetch_add(1, Ordering::SeqCst);
                    }
                    delete_started_e.store(true, Ordering::SeqCst);
                    containers_e.lock().unwrap().remove(&id_b_e);
                    return Ok(Value::Null);
                }
                panic!("unexpected {method} {path}");
            },
            |script, _, _| {
                if script == STORAGE_BARRIER {
                    return Ok(STORAGE_BARRIER_DONE.into());
                }
                Ok(String::new())
            },
            || {
                let engine = Engine::connect_cleanup(&f.candidate).unwrap();
                let cleaned =
                    cleanup_owned(&f.candidate, &engine, receipt.clone(), &f.root, true).unwrap();
                assert_eq!(cleaned.phase, "removed");
            },
        );
        // When no container requires a restart-policy update, stop_owned performs 2 inspects
        // per container (merged disarm+prepare preflight, then terminal observe).
        // With verified terminal-ID reuse, remove_owned_resources_parallel_verified skips
        // any additional pre-DELETE inspect completely (0 cleanup_inspect calls).
        assert_eq!(
            pre_delete_a_inspects.load(Ordering::SeqCst),
            2,
            "merged already-disarmed preflight + terminal-ID reuse must perform 2 pre-DELETE inspects for container a"
        );
        assert_eq!(
            pre_delete_b_inspects.load(Ordering::SeqCst),
            2,
            "merged already-disarmed preflight + terminal-ID reuse must perform 2 pre-DELETE inspects for container b"
        );
        assert_eq!(
            cleanup_inspect_calls.load(Ordering::SeqCst),
            0,
            "verified terminal-ID reuse must not spawn cleanup_inspect"
        );
        assert_eq!(
            cleanup_remove_calls.load(Ordering::SeqCst),
            2,
            "production parallel cleanup_remove workers must issue both DELETEs"
        );
        assert!(delete_404_issued.load(Ordering::SeqCst));
        assert!(
            post_404_inspects.load(Ordering::SeqCst) >= 1,
            "must independently inspect container after DELETE 404"
        );

        // Case 2: DELETE returns 404, but independent post-404 inspect still observes the
        // container -> must refuse with graph_cleanup_uncertain and keep cleanup-intent.
        let f2 = PortableFixture::new();
        let mut receipt2 = base_receipt(&f2, "running");
        let res_a2 = container_resource(&f2.run, "a", Some(&id_a), "running", None);
        let res_b2 = container_resource(&f2.run, "b", Some(&id_b), "running", None);
        receipt2
            .resources
            .insert("container:a".into(), res_a2.clone());
        receipt2
            .resources
            .insert("container:b".into(), res_b2.clone());
        state::write(&f2.root.join("state.json"), &receipt2).unwrap();

        let containers2: Arc<Mutex<HashMap<String, Value>>> =
            Arc::new(Mutex::new(HashMap::from([
                (
                    id_a.clone(),
                    inspected_container(&receipt2, &res_a2, &id_a, "exited", false, false, ""),
                ),
                (
                    id_b.clone(),
                    inspected_container(&receipt2, &res_b2, &id_b, "exited", false, false, ""),
                ),
            ])));
        let containers2_e = Arc::clone(&containers2);
        let id_a2 = id_a.clone();
        let id_b2 = id_b.clone();
        with_concurrent_provider(
            &f2.candidate,
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET
                    && path.starts_with("/v1.53/containers/")
                    && path.ends_with("/json")
                {
                    let target = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .strip_suffix("/json")
                        .unwrap();
                    let map = containers2_e.lock().unwrap();
                    if let Some(v) = map.get(target) {
                        return Ok(v.clone());
                    }
                    if let Some(v) = map
                        .values()
                        .find(|v| v["Name"].as_str() == Some(&format!("/{target}")))
                    {
                        return Ok(v.clone());
                    }
                    return Err(CandidateError::new("engine_not_found", "not found"));
                }
                if method == Method::DELETE && path == format!("/v1.53/containers/{id_a2}?v=true") {
                    // Return 404 WITHOUT removing from containers2, so post-404 inspect sees it.
                    return Err(CandidateError::new("engine_not_found", "spurious 404"));
                }
                if method == Method::DELETE && path == format!("/v1.53/containers/{id_b2}?v=true") {
                    containers2_e.lock().unwrap().remove(&id_b2);
                    return Ok(Value::Null);
                }
                panic!("unexpected {method} {path}");
            },
            |script, _, _| {
                if script == STORAGE_BARRIER {
                    return Ok(STORAGE_BARRIER_DONE.into());
                }
                Ok(String::new())
            },
            || {
                let engine = Engine::connect_cleanup(&f2.candidate).unwrap();
                let err = cleanup_owned(&f2.candidate, &engine, receipt2.clone(), &f2.root, true)
                    .unwrap_err();
                assert_eq!(err.code, "graph_cleanup_uncertain");
                let persisted: Receipt =
                    serde_json::from_slice(&fs::read(f2.root.join("state.json")).unwrap()).unwrap();
                assert_eq!(persisted.phase, "cleanup-intent");
            },
        );
    }

    #[test]
    fn cleanup_post_resource_partial_failure_recovers_from_durable_intent_and_runs_storage_barrier()
    {
        let f = PortableFixture::new();
        let id_a = "1".repeat(64);
        let mut receipt = base_receipt(&f, "running");
        let res_a = container_resource(&f.run, "a", Some(&id_a), "running", None);
        receipt
            .resources
            .insert("container:a".into(), res_a.clone());
        // Effectful startup sibling (`control_only: false` with guest_root + service generation)
        // so both `startup::cleanup_guest(..., true)` and `startup::verify_cleanup` execute
        // alongside `probes::cleanup` on the real production parallel teardown branch.
        let mut startup_services = BTreeMap::new();
        startup_services.insert(
            "a".into(),
            startup::Service {
                generation: "f".repeat(32),
                bindings: BTreeMap::new(),
                phase: startup::Phase::Prepared,
                started_at: None,
            },
        );
        receipt.relay_startup = Some(startup::Startup {
            control_only: false,
            guest_root: Some((1, 2)),
            control_root: f.root.join("startup-control"),
            control_generation: None,
            artifact: "d".repeat(64),
            services: startup_services,
        });
        let probe_binary = format!("/storage/hack-native-http-probe/{}", "e".repeat(64));
        receipt.probes.insert(
            "a".into(),
            probes::Probe {
                config: super::super::http_probe::HttpProbe {
                    port: 3000,
                    path: "/health".into(),
                    interval_ms: 500,
                    timeout_ms: 500,
                    start_period_ms: 0,
                    start_interval_ms: None,
                    retries: 1,
                    policy: None,
                },
                allocation: "1".repeat(32),
                generation: "2".repeat(32),
                binary: probe_binary,
                uid: 0,
                gid: 0,
                exec_id: None,
                started_ms: 0,
                phase: "allocated".into(),
                start_interval_argv: true,
            },
        );
        state::write(&f.root.join("state.json"), &receipt).unwrap();

        let containers: Arc<Mutex<HashMap<String, Value>>> =
            Arc::new(Mutex::new(HashMap::from([(
                id_a.clone(),
                inspected_container(&receipt, &res_a, &id_a, "exited", false, false, ""),
            )])));
        let fail_probe_remove = Arc::new(AtomicBool::new(true));
        let startup_check_calls = Arc::new(AtomicUsize::new(0));
        let startup_remove_calls = Arc::new(AtomicUsize::new(0));
        let startup_absent_calls = Arc::new(AtomicUsize::new(0));
        let probe_remove_calls = Arc::new(AtomicUsize::new(0));
        let barrier_calls = Arc::new(AtomicUsize::new(0));
        let barrier_saw_cleanup_intent = Arc::new(AtomicBool::new(false));
        let startup_remove_threads = Arc::new(Mutex::new(Vec::<String>::new()));
        let probe_remove_threads = Arc::new(Mutex::new(Vec::<String>::new()));

        let containers_e = Arc::clone(&containers);
        let id_a_e = id_a.clone();
        let fail_probe_e = Arc::clone(&fail_probe_remove);
        let startup_check_e = Arc::clone(&startup_check_calls);
        let startup_remove_e = Arc::clone(&startup_remove_calls);
        let startup_absent_e = Arc::clone(&startup_absent_calls);
        let probe_calls_e = Arc::clone(&probe_remove_calls);
        let barrier_calls_e = Arc::clone(&barrier_calls);
        let barrier_saw_e = Arc::clone(&barrier_saw_cleanup_intent);
        let startup_threads_e = Arc::clone(&startup_remove_threads);
        let probe_threads_e = Arc::clone(&probe_remove_threads);
        let state_path_e = f.root.join("state.json");

        with_concurrent_provider(
            &f.candidate,
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET
                    && path.starts_with("/v1.53/containers/")
                    && path.ends_with("/json")
                {
                    let target = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .strip_suffix("/json")
                        .unwrap();
                    let map = containers_e.lock().unwrap();
                    if let Some(v) = map.get(target) {
                        return Ok(v.clone());
                    }
                    if let Some(v) = map
                        .values()
                        .find(|v| v["Name"].as_str() == Some(&format!("/{target}")))
                    {
                        return Ok(v.clone());
                    }
                    return Err(CandidateError::new("engine_not_found", "not found"));
                }
                if method == Method::DELETE && path == format!("/v1.53/containers/{id_a_e}?v=true")
                {
                    containers_e.lock().unwrap().remove(&id_a_e);
                    return Ok(Value::Null);
                }
                panic!("unexpected {method} {path}");
            },
            move |script, args, _| {
                if script == STORAGE_BARRIER {
                    let persisted: Receipt =
                        serde_json::from_slice(&fs::read(&state_path_e).unwrap()).unwrap();
                    if persisted.phase == "cleanup-intent" {
                        barrier_saw_e.store(true, Ordering::SeqCst);
                    }
                    barrier_calls_e.fetch_add(1, Ordering::SeqCst);
                    return Ok(STORAGE_BARRIER_DONE.into());
                }
                if script.contains("startup-cleanup-v1") {
                    match args.get(4).copied() {
                        Some("check") => {
                            startup_check_e.fetch_add(1, Ordering::SeqCst);
                        }
                        Some("remove") => {
                            startup_remove_e.fetch_add(1, Ordering::SeqCst);
                            if let Some(name) = std::thread::current().name() {
                                startup_threads_e.lock().unwrap().push(name.to_owned());
                            }
                        }
                        other => panic!("unexpected startup cleanup mode {other:?}"),
                    }
                    return Ok("startup-cleanup-v1\n".into());
                }
                if script.contains("startup-absent-v1") {
                    startup_absent_e.fetch_add(1, Ordering::SeqCst);
                    return Ok("startup-absent-v1\n".into());
                }
                if args.first().copied() == Some("remove") {
                    probe_calls_e.fetch_add(1, Ordering::SeqCst);
                    if let Some(name) = std::thread::current().name() {
                        probe_threads_e.lock().unwrap().push(name.to_owned());
                    }
                    if fail_probe_e.load(Ordering::SeqCst) {
                        return Err(CandidateError::new(
                            "guest_command_failed",
                            "simulated probe cleanup failure",
                        ));
                    }
                    return Ok("probe-storage-ready\n".into());
                }
                panic!("unexpected guest script args={args:?}");
            },
            || {
                let engine = Engine::connect_cleanup(&f.candidate).unwrap();
                // Attempt 1: effectful startup sibling retires and verifies absence on its
                // parallel teardown worker while probes cleanup fails on its worker.
                let err = cleanup_owned(&f.candidate, &engine, receipt.clone(), &f.root, true)
                    .unwrap_err();
                assert_eq!(err.code, "guest_command_failed");
                assert_eq!(barrier_calls.load(Ordering::SeqCst), 0);
                let intent: Receipt =
                    serde_json::from_slice(&fs::read(f.root.join("state.json")).unwrap()).unwrap();
                assert_eq!(intent.phase, "cleanup-intent");

                // Attempt 2: restart cleanup from durable cleanup-intent; both post-resource
                // branches succeed and the storage barrier runs BEFORE final receipt commit.
                fail_probe_remove.store(false, Ordering::SeqCst);
                let final_receipt =
                    cleanup_owned(&f.candidate, &engine, intent, &f.root, true).unwrap();
                assert_eq!(final_receipt.phase, "removed");
                let persisted: Receipt =
                    serde_json::from_slice(&fs::read(f.root.join("state.json")).unwrap()).unwrap();
                assert_eq!(persisted.phase, "removed");
            },
        );
        assert_eq!(startup_check_calls.load(Ordering::SeqCst), 2);
        assert_eq!(startup_remove_calls.load(Ordering::SeqCst), 2);
        assert_eq!(startup_absent_calls.load(Ordering::SeqCst), 2);
        assert_eq!(probe_remove_calls.load(Ordering::SeqCst), 2);
        assert!(
            startup_remove_threads
                .lock()
                .unwrap()
                .iter()
                .any(|name| name == "teardown_startup"),
            "startup cleanup must run on the production parallel teardown_startup worker"
        );
        assert!(
            probe_remove_threads
                .lock()
                .unwrap()
                .iter()
                .any(|name| name == "teardown_probes"),
            "probe cleanup must run on the production parallel teardown_probes worker"
        );
        assert_eq!(barrier_calls.load(Ordering::SeqCst), 1);
        assert!(
            barrier_saw_cleanup_intent.load(Ordering::SeqCst),
            "storage barrier must execute before final receipt replaces cleanup-intent"
        );
    }

    #[test]
    fn cleanup_owned_fenced_checks_host_proof_before_each_environment_slot() {
        let f = PortableFixture::new();
        let id_a = "1".repeat(64);
        let id_b = "2".repeat(64);
        let mut receipt = base_receipt(&f, "running");
        receipt.environment_attached = true;
        let mut res_a = container_resource(&f.run, "a", Some(&id_a), "running", None);
        let mut res_b = container_resource(&f.run, "b", Some(&id_b), "running", None);
        res_a.name = format!("hkg-{}-container-0", f.run);
        res_b.name = format!("hkg-{}-container-1", f.run);
        receipt
            .resources
            .insert("container:a".into(), res_a.clone());
        receipt
            .resources
            .insert("container:b".into(), res_b.clone());
        state::write(&f.root.join("state.json"), &receipt).unwrap();

        let boot = f
            .owner
            .guest_boot_id
            .clone()
            .expect("portable fixture guest boot id");
        let slot_a = format!("hack-env-lease-{boot}-{}", "a".repeat(32));
        let slot_b = format!("hack-env-lease-{boot}-{}", "b".repeat(32));
        let env_dir = f.candidate.state_root.join("run/environment-leases");
        state::private_directory(&env_dir).unwrap();
        for (slot, service, container) in [(&slot_a, "a", &res_a.name), (&slot_b, "b", &res_b.name)]
        {
            state::write(
                &env_dir.join(format!("{slot}.json")),
                &json!({
                    "version": 1,
                    "graph": { "run": f.run, "container": container },
                    "service": service,
                    "slot": slot,
                    "incarnation": f.owner.token,
                    "boot": boot,
                }),
            )
            .unwrap();
        }

        let containers: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(HashMap::from([
            (
                id_a.clone(),
                inspected_container(&receipt, &res_a, &id_a, "exited", false, false, ""),
            ),
            (
                id_b.clone(),
                inspected_container(&receipt, &res_b, &id_b, "exited", false, false, ""),
            ),
        ])));
        let retired_slots = Arc::new(Mutex::new(Vec::<String>::new()));
        let containers_e = Arc::clone(&containers);
        let retired_e = Arc::clone(&retired_slots);
        let retired_fence = Arc::clone(&retired_slots);
        let id_a_e = id_a.clone();
        let id_b_e = id_b.clone();

        with_concurrent_provider(
            &f.candidate,
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET
                    && path.starts_with("/v1.53/containers/")
                    && path.ends_with("/json")
                {
                    let target = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .strip_suffix("/json")
                        .unwrap();
                    let map = containers_e.lock().unwrap();
                    if let Some(v) = map.get(target) {
                        return Ok(v.clone());
                    }
                    if let Some(v) = map
                        .values()
                        .find(|v| v["Name"].as_str() == Some(&format!("/{target}")))
                    {
                        return Ok(v.clone());
                    }
                    return Err(CandidateError::new("engine_not_found", "not found"));
                }
                if method == Method::DELETE && path == format!("/v1.53/containers/{id_a_e}?v=true")
                {
                    containers_e.lock().unwrap().remove(&id_a_e);
                    return Ok(Value::Null);
                }
                if method == Method::DELETE && path == format!("/v1.53/containers/{id_b_e}?v=true")
                {
                    containers_e.lock().unwrap().remove(&id_b_e);
                    return Ok(Value::Null);
                }
                panic!("unexpected {method} {path}");
            },
            move |script, args, _| {
                if script.contains("environment-removed-v1") {
                    retired_e.lock().unwrap().push(args[0].to_owned());
                    return Ok("environment-removed-v1\n".into());
                }
                if script == STORAGE_BARRIER {
                    panic!("storage barrier must not run after host proof loss");
                }
                Ok(String::new())
            },
            || {
                let engine = Engine::connect_cleanup(&f.candidate).unwrap();
                let err = cleanup_owned_fenced(
                    &f.candidate,
                    &engine,
                    receipt.clone(),
                    &f.root,
                    true,
                    false,
                    || {
                        if !retired_fence.lock().unwrap().is_empty() {
                            return Err(error(
                                "host_proof_lost",
                                "Independent host proof lost after first environment slot.",
                            ));
                        }
                        Ok(())
                    },
                )
                .unwrap_err();
                assert_eq!(err.code, "host_proof_lost");
                let persisted: Receipt =
                    serde_json::from_slice(&fs::read(f.root.join("state.json")).unwrap()).unwrap();
                assert_eq!(persisted.phase, "cleanup-intent");
            },
        );
        let retired = retired_slots.lock().unwrap();
        assert_eq!(
            retired.len(),
            1,
            "fenced recovery must stop immediately after host proof loss between slots: {retired:?}"
        );
        assert!(
            !retired.contains(&slot_b) || !retired.contains(&slot_a),
            "second environment slot must remain untouched after host proof loss"
        );
    }

    #[test]
    fn verify_graph_using_fails_closed_on_mismatched_network_and_invalid_cleanup_journal() {
        let f = PortableFixture::new();
        let net_id = "1".repeat(64);
        let container_id = "2".repeat(64);
        let mut receipt = base_receipt(&f, "ready-observed");
        receipt.namespace = "a".repeat(64);
        let net: Resource = serde_json::from_value(json!({
            "kind": "network",
            "key": "default",
            "name": format!("hkg-{}-network-0", f.run),
            "id": net_id,
            "image": null,
            "phase": "created",
        }))
        .unwrap();
        let mut web = container_resource(&f.run, "web", Some(&container_id), "started", None);
        web.name = format!("hkg-{}-container-0", f.run);
        receipt.readiness.insert("web".into(), Condition::Started);
        receipt
            .resources
            .insert("network:default".into(), net.clone());
        receipt
            .resources
            .insert("container:web".into(), web.clone());
        state::write(&f.root.join("state.json"), &receipt).unwrap();

        let bad_driver = Arc::new(AtomicBool::new(true));
        let bad_driver_e = Arc::clone(&bad_driver);
        let net_labels = expected_labels(&receipt, &net);
        let net_name = net.name.clone();
        let net_id_e = net_id.clone();
        let container_json =
            inspected_container(&receipt, &web, &container_id, "running", true, false, "");
        let container_id_e = container_id.clone();

        with_concurrent_provider(
            &f.candidate,
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET && path == format!("/v1.53/networks/{net_id_e}") {
                    let driver = if bad_driver_e.load(Ordering::SeqCst) {
                        "host"
                    } else {
                        "bridge"
                    };
                    return Ok(json!({
                        "Id": net_id_e,
                        "Name": net_name,
                        "Driver": driver,
                        "Internal": true,
                        "Labels": net_labels,
                    }));
                }
                if method == Method::GET
                    && path == format!("/v1.53/containers/{container_id_e}/json")
                {
                    return Ok(container_json.clone());
                }
                panic!("unexpected {method} {path}");
            },
            |_, _, _| panic!("unexpected guest execute"),
            || {
                let engine = Engine::connect_cleanup(&f.candidate).unwrap();

                // 1. Mismatched network driver fails closed (proving foreground
                //    owner_status cannot skip resource identity verification).
                let err = verify_graph_using(&f.candidate, &engine, &f.run)
                    .err()
                    .expect("mismatched network driver must fail closed");
                assert_eq!(err.code, "graph_resource_identity");

                // 2. Valid network + container passes verification.
                bad_driver.store(false, Ordering::SeqCst);
                let verified = verify_graph_using(&f.candidate, &engine, &f.run).unwrap();
                assert_eq!(verified.receipt.run, f.run);

                // 3. Invalid interrupted-start cleanup journal fails closed on macOS.
                #[cfg(target_os = "macos")]
                {
                    let bad_journal = f.root.join("interrupted-start-cleanup.json");
                    fs::write(&bad_journal, b"{not valid json").unwrap();
                    let err = verify_graph_using(&f.candidate, &engine, &f.run)
                        .err()
                        .expect("corrupt interrupted-start cleanup journal must fail closed");
                    assert_ne!(err.code, "");
                    fs::remove_file(&bad_journal).unwrap();
                }

                // 4. Archived non-removed receipt fails closed with graph_confirmation_location.
                let archived_dir = archive::path(&f.candidate, &f.run).unwrap();
                state::private_directory(&archived_dir).unwrap();
                state::write(&archived_dir.join("state.json"), &receipt).unwrap();
                fs::remove_dir_all(&f.root).unwrap();
                let err = verify_graph_using(&f.candidate, &engine, &f.run)
                    .err()
                    .expect("archived non-removed receipt must fail closed");
                assert_eq!(err.code, "graph_confirmation_location");
            },
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn host_relay_inspect_cleanup_checks_by_name_strictly_after_by_id_404() {
        let f = PortableFixture::new();
        let id_a = "1".repeat(64);
        let id_b = "2".repeat(64);
        let mut receipt = base_receipt(&f, "stopped-data-retained");
        receipt.namespace = "a".repeat(64);
        let mut res_a = container_resource(&f.run, "a", Some(&id_a), "absent", None);
        let mut res_b = container_resource(&f.run, "b", Some(&id_b), "absent", None);
        res_a.name = format!("hkg-{}-container-0", f.run);
        res_b.name = format!("hkg-{}-container-1", f.run);
        receipt.readiness.insert("a".into(), Condition::Started);
        receipt.readiness.insert("b".into(), Condition::Started);
        receipt
            .resources
            .insert("container:a".into(), res_a.clone());
        receipt
            .resources
            .insert("container:b".into(), res_b.clone());
        state::write(&f.root.join("state.json"), &receipt).unwrap();

        let by_id_a_done = Arc::new(AtomicBool::new(false));
        let by_id_b_done = Arc::new(AtomicBool::new(false));
        let inject_replacement_b = Arc::new(AtomicBool::new(false));
        let inspect_threads = Arc::new(Mutex::new(std::collections::HashSet::<
            std::thread::ThreadId,
        >::new()));

        let by_id_a_e = Arc::clone(&by_id_a_done);
        let by_id_b_e = Arc::clone(&by_id_b_done);
        let inject_e = Arc::clone(&inject_replacement_b);
        let threads_e = Arc::clone(&inspect_threads);
        let id_a_e = id_a.clone();
        let id_b_e = id_b.clone();
        let name_a = res_a.name.clone();
        let name_b = res_b.name.clone();
        let replacement_b = inspected_container(
            &receipt,
            &res_b,
            &"9".repeat(64),
            "running",
            true,
            false,
            "",
        );

        with_concurrent_provider(
            &f.candidate,
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{id_a_e}/json") {
                    threads_e
                        .lock()
                        .unwrap()
                        .insert(std::thread::current().id());
                    by_id_a_e.store(true, Ordering::SeqCst);
                    return Err(CandidateError::new("engine_not_found", "absent by id"));
                }
                if method == Method::GET && path == format!("/v1.53/containers/{name_a}/json") {
                    assert!(
                        by_id_a_e.load(Ordering::SeqCst),
                        "by_name lookup for container:a must run strictly after by_id 404"
                    );
                    return Err(CandidateError::new("engine_not_found", "absent by name"));
                }
                if method == Method::GET && path == format!("/v1.53/containers/{id_b_e}/json") {
                    threads_e
                        .lock()
                        .unwrap()
                        .insert(std::thread::current().id());
                    by_id_b_e.store(true, Ordering::SeqCst);
                    return Err(CandidateError::new("engine_not_found", "absent by id"));
                }
                if method == Method::GET && path == format!("/v1.53/containers/{name_b}/json") {
                    assert!(
                        by_id_b_e.load(Ordering::SeqCst),
                        "by_name lookup for container:b must run strictly after by_id 404"
                    );
                    if inject_e.load(Ordering::SeqCst) {
                        return Ok(replacement_b.clone());
                    }
                    return Err(CandidateError::new("engine_not_found", "absent by name"));
                }
                panic!("unexpected {method} {path}");
            },
            |_, _, _| panic!("unexpected guest execute"),
            || {
                let engine = Engine::connect_cleanup(&f.candidate).unwrap();
                let boot = engine.guest().boot_id();
                let environment =
                    environment::cleanup_inventory(&f.candidate, &engine, &receipt, &f.root)
                        .unwrap();
                let bridges: bridges::cleanup::Selection = serde_json::from_value(json!({
                    "version": 1,
                    "owner": receipt.owner,
                    "boot": boot,
                    "run": receipt.run,
                    "plan": receipt.plan_id,
                    "capacity": 0,
                    "serial": 0,
                    "selected": {}
                }))
                .unwrap();
                state::write(&f.root.join("relay-cleanup-bridges.json"), &bridges).unwrap();

                // 1. Both containers absent by ID then by name: succeeds using parallel workers.
                host_relay::inspect_cleanup(
                    &f.candidate,
                    &engine,
                    &receipt,
                    false,
                    &environment,
                    &bridges,
                )
                .unwrap();
                assert!(by_id_a_done.load(Ordering::SeqCst));
                assert!(by_id_b_done.load(Ordering::SeqCst));
                assert!(
                    inspect_threads.lock().unwrap().len() >= 2,
                    "independent resources should inspect on parallel worker threads"
                );

                // 2. Replacement container appearing under reserved name after by_id 404 is refused.
                by_id_a_done.store(false, Ordering::SeqCst);
                by_id_b_done.store(false, Ordering::SeqCst);
                inject_replacement_b.store(true, Ordering::SeqCst);
                let err = host_relay::inspect_cleanup(
                    &f.candidate,
                    &engine,
                    &receipt,
                    false,
                    &environment,
                    &bridges,
                )
                .unwrap_err();
                assert_eq!(err.code, "graph_relay_identity");
            },
        );
    }

    #[test]
    fn service_exec_pinned_enforces_pins_liveness_and_started_at_identity() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let f = PortableFixture::new();
        let container_id = "2".repeat(64);
        let mut receipt = base_receipt(&f, "ready-observed");
        receipt.namespace = "a".repeat(64);
        let mut web = container_resource(&f.run, "web", Some(&container_id), "started", None);
        web.name = format!("hkg-{}-container-0", f.run);
        receipt.readiness.insert("web".into(), Condition::Started);
        receipt
            .resources
            .insert("container:web".into(), web.clone());
        state::write(&f.root.join("state.json"), &receipt).unwrap();
        let generation = service_exec_generation(&receipt).unwrap();

        // Bind a fake Docker engine Unix socket at the fixture's docker.sock so
        // `Engine::service_exec` runs end-to-end.
        let real_data_dir = f.owner.real_data_dir(&f.candidate).unwrap();
        fs::create_dir_all(&real_data_dir).unwrap();
        let sock_path = f.owner.data_dir().join("docker.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        listener.set_nonblocking(true).unwrap();

        let stop_server = Arc::new(AtomicBool::new(false));
        let exec_create_calls = Arc::new(AtomicUsize::new(0));
        let stop_s = Arc::clone(&stop_server);
        let exec_calls_s = Arc::clone(&exec_create_calls);
        let container_id_s = container_id.clone();
        let exec_id = "7".repeat(64);
        let exec_id_s = exec_id.clone();

        let server_thread = std::thread::spawn(move || {
            while !stop_s.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(3)))
                            .unwrap();
                        stream
                            .set_write_timeout(Some(Duration::from_secs(3)))
                            .unwrap();
                        let mut req_line = String::new();
                        let mut content_len = 0usize;
                        {
                            let mut reader = BufReader::new(&mut stream);
                            if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                                continue;
                            }
                            loop {
                                let mut hdr = String::new();
                                if reader.read_line(&mut hdr).unwrap_or(0) == 0 || hdr == "\r\n" {
                                    break;
                                }
                                if let Some(rest) =
                                    hdr.to_ascii_lowercase().strip_prefix("content-length:")
                                {
                                    content_len = rest.trim().parse().unwrap_or(0);
                                }
                            }
                            if content_len > 0 {
                                let mut discard = vec![0u8; content_len];
                                let _ = std::io::Read::read_exact(&mut reader, &mut discard);
                            }
                        }
                        if req_line
                            .starts_with(&format!("POST /v1.53/containers/{container_id_s}/exec "))
                        {
                            exec_calls_s.fetch_add(1, Ordering::SeqCst);
                            let body = format!(r#"{{"Id":"{exec_id_s}"}}"#);
                            let resp = format!(
                                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        } else if req_line
                            .starts_with(&format!("POST /v1.53/exec/{exec_id_s}/start "))
                        {
                            let mut resp = b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n".to_vec();
                            // Multiplexed stdout frame (stream=1, len=3, payload="ok\n")
                            resp.extend_from_slice(b"\x01\0\0\0\0\0\0\x03ok\n");
                            let _ = stream.write_all(&resp);
                        } else if req_line
                            .starts_with(&format!("GET /v1.53/exec/{exec_id_s}/json "))
                        {
                            let body = format!(
                                r#"{{"ID":"{exec_id_s}","ContainerID":"{container_id_s}","Running":false,"ExitCode":0}}"#
                            );
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        // Mode controls what the second (post-exec) container inspect returns:
        // 0 = stable StartedAt, 1 = restarted with new StartedAt, 2 = container disappeared (404).
        let post_exec_mode = Arc::new(AtomicUsize::new(0));
        let inspect_calls = Arc::new(AtomicUsize::new(0));
        let post_mode_e = Arc::clone(&post_exec_mode);
        let inspect_calls_e = Arc::clone(&inspect_calls);
        let container_id_e = container_id.clone();
        let mut base_container =
            inspected_container(&receipt, &web, &container_id, "running", true, false, "");
        base_container["HostConfig"]["Mounts"] = json!([]);
        base_container["State"]["StartedAt"] = json!("2026-09-17T00:00:00.000000000Z");

        with_concurrent_provider(
            &f.candidate,
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET
                    && path == format!("/v1.53/containers/{container_id_e}/json")
                {
                    let call_idx = inspect_calls_e.fetch_add(1, Ordering::SeqCst);
                    let mode = post_mode_e.load(Ordering::SeqCst);
                    if call_idx % 2 == 1 {
                        if mode == 1 {
                            let mut restarted = base_container.clone();
                            restarted["State"]["StartedAt"] =
                                json!("2026-09-17T00:05:00.000000000Z");
                            return Ok(restarted);
                        }
                        if mode == 2 {
                            return Err(CandidateError::new("engine_not_found", "gone"));
                        }
                    }
                    return Ok(base_container.clone());
                }
                panic!("unexpected {method} {path}");
            },
            |_, _, _| panic!("unexpected guest execute"),
            || {
                let argv = vec!["/bin/true".into()];
                fn make_opts<'a>(
                    run: &'a str,
                    plan: &'a str,
                    cid: &'a str,
                    generation_id: &'a str,
                    argv: &'a [String],
                ) -> PinnedServiceExecOptions<'a> {
                    PinnedServiceExecOptions {
                        run,
                        service: "web",
                        expected_plan: plan,
                        expected_container: cid,
                        expected_generation: generation_id,
                        argv,
                        workdir: None,
                        timeout: Duration::from_secs(5),
                    }
                }

                // 1. Stale plan, container, or generation refuses BEFORE dispatch (0 exec calls).
                let wrong = "9".repeat(64);
                for stale in [
                    make_opts(&f.run, &wrong, &container_id, &generation, &argv),
                    make_opts(&f.run, &receipt.plan_id, &wrong, &generation, &argv),
                    make_opts(&f.run, &receipt.plan_id, &container_id, &wrong, &argv),
                ] {
                    let err = service_exec_pinned(&f.candidate, stale)
                        .err()
                        .expect("stale pin must be refused");
                    assert_eq!(err.code, "graph_service_exec");
                }
                assert_eq!(exec_create_calls.load(Ordering::SeqCst), 0);

                // 2. Final pre-effect liveness failure (after inspect, before exec) aborts
                //    with zero exec calls.
                inspect_calls.store(0, Ordering::SeqCst);
                let live_after_inspect = || {
                    if inspect_calls.load(Ordering::SeqCst) > 0 {
                        return Err(CandidateError::new(
                            "service_client_disconnected",
                            "client dropped right before dispatch",
                        ));
                    }
                    Ok(())
                };
                let err = service_exec_pinned_checked(
                    &f.candidate,
                    make_opts(&f.run, &receipt.plan_id, &container_id, &generation, &argv),
                    &live_after_inspect,
                )
                .err()
                .expect("disconnected caller must abort before dispatch");
                assert_eq!(err.code, "service_client_disconnected");
                assert_eq!(exec_create_calls.load(Ordering::SeqCst), 0);

                // 3. Stable StartedAt before and after exec succeeds.
                inspect_calls.store(0, Ordering::SeqCst);
                post_exec_mode.store(0, Ordering::SeqCst);
                let ok = service_exec_pinned_checked(
                    &f.candidate,
                    make_opts(&f.run, &receipt.plan_id, &container_id, &generation, &argv),
                    &|| Ok(()),
                )
                .unwrap();
                assert_eq!(ok.exit_code, 0);
                assert_eq!(ok.stdout_base64, "b2sK"); // base64("ok\n")
                assert_eq!(exec_create_calls.load(Ordering::SeqCst), 1);

                // 4. Container restarted under same ID after dispatch -> graph_service_exec_uncertain.
                inspect_calls.store(0, Ordering::SeqCst);
                post_exec_mode.store(1, Ordering::SeqCst);
                let err = service_exec_pinned_checked(
                    &f.candidate,
                    make_opts(&f.run, &receipt.plan_id, &container_id, &generation, &argv),
                    &|| Ok(()),
                )
                .err()
                .expect("StartedAt change after dispatch must return uncertain");
                assert_eq!(err.code, "graph_service_exec_uncertain");

                // 5. Container disappeared after dispatch -> graph_service_exec_uncertain.
                inspect_calls.store(0, Ordering::SeqCst);
                post_exec_mode.store(2, Ordering::SeqCst);
                let err = service_exec_pinned_checked(
                    &f.candidate,
                    make_opts(&f.run, &receipt.plan_id, &container_id, &generation, &argv),
                    &|| Ok(()),
                )
                .err()
                .expect("missing container after dispatch must return uncertain");
                assert_eq!(err.code, "graph_service_exec_uncertain");
            },
        );

        stop_server.store(true, Ordering::SeqCst);
        let _ = server_thread.join();
    }

    #[test]
    fn service_exec_pinned_disconnect_during_exec_create_never_starts_exec() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let f = PortableFixture::new();
        let container_id = "2".repeat(64);
        let mut receipt = base_receipt(&f, "ready-observed");
        receipt.namespace = "a".repeat(64);
        let mut web = container_resource(&f.run, "web", Some(&container_id), "started", None);
        web.name = format!("hkg-{}-container-0", f.run);
        receipt.readiness.insert("web".into(), Condition::Started);
        receipt
            .resources
            .insert("container:web".into(), web.clone());
        state::write(&f.root.join("state.json"), &receipt).unwrap();
        let generation = service_exec_generation(&receipt).unwrap();

        let real_data_dir = f.owner.real_data_dir(&f.candidate).unwrap();
        fs::create_dir_all(&real_data_dir).unwrap();
        let sock_path = f.owner.data_dir().join("docker.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        listener.set_nonblocking(true).unwrap();

        let stop_server = Arc::new(AtomicBool::new(false));
        let client_disconnected = Arc::new(AtomicBool::new(false));
        let exec_create_calls = Arc::new(AtomicUsize::new(0));
        let exec_start_calls = Arc::new(AtomicUsize::new(0));
        let (create_entered_tx, create_entered_rx) = std::sync::mpsc::channel();
        let (release_create_tx, release_create_rx) = std::sync::mpsc::channel();

        let stop_s = Arc::clone(&stop_server);
        let exec_create_s = Arc::clone(&exec_create_calls);
        let exec_start_s = Arc::clone(&exec_start_calls);
        let container_id_s = container_id.clone();
        let exec_id = "7".repeat(64);
        let exec_id_s = exec_id.clone();

        let server_thread = std::thread::spawn(move || {
            while !stop_s.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(3)))
                            .unwrap();
                        stream
                            .set_write_timeout(Some(Duration::from_secs(3)))
                            .unwrap();
                        let mut req_line = String::new();
                        let mut content_len = 0usize;
                        {
                            let mut reader = BufReader::new(&mut stream);
                            if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                                continue;
                            }
                            loop {
                                let mut hdr = String::new();
                                if reader.read_line(&mut hdr).unwrap_or(0) == 0 || hdr == "\r\n" {
                                    break;
                                }
                                if let Some(rest) =
                                    hdr.to_ascii_lowercase().strip_prefix("content-length:")
                                {
                                    content_len = rest.trim().parse().unwrap_or(0);
                                }
                            }
                            if content_len > 0 {
                                let mut discard = vec![0u8; content_len];
                                let _ = std::io::Read::read_exact(&mut reader, &mut discard);
                            }
                        }
                        if req_line
                            .starts_with(&format!("POST /v1.53/containers/{container_id_s}/exec "))
                        {
                            exec_create_s.fetch_add(1, Ordering::SeqCst);
                            let _ = create_entered_tx.send(());
                            let _ = release_create_rx.recv_timeout(Duration::from_secs(5));
                            let body = format!(r#"{{"Id":"{exec_id_s}"}}"#);
                            let resp = format!(
                                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        } else if req_line
                            .starts_with(&format!("POST /v1.53/exec/{exec_id_s}/start "))
                        {
                            exec_start_s.fetch_add(1, Ordering::SeqCst);
                            let mut resp = b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n".to_vec();
                            resp.extend_from_slice(b"\x01\0\0\0\0\0\0\x03ok\n");
                            let _ = stream.write_all(&resp);
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let client_disconnected_w = Arc::clone(&client_disconnected);
        let disconnect_driver = std::thread::spawn(move || {
            create_entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("POST /containers/{id}/exec must arrive");
            client_disconnected_w.store(true, Ordering::SeqCst);
            let _ = release_create_tx.send(());
        });

        let container_id_e = container_id.clone();
        let mut base_container =
            inspected_container(&receipt, &web, &container_id, "running", true, false, "");
        base_container["HostConfig"]["Mounts"] = json!([]);
        base_container["State"]["StartedAt"] = json!("2026-09-17T00:00:00.000000000Z");

        with_concurrent_provider(
            &f.candidate,
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET
                    && path == format!("/v1.53/containers/{container_id_e}/json")
                {
                    return Ok(base_container.clone());
                }
                panic!("unexpected {method} {path}");
            },
            |_, _, _| panic!("unexpected guest execute"),
            || {
                let argv = vec!["/bin/true".into()];
                let disconnected_flag = Arc::clone(&client_disconnected);
                let live = || {
                    if disconnected_flag.load(Ordering::SeqCst) {
                        return Err(CandidateError::new(
                            "service_client_disconnected",
                            "client disconnected while exec create was in flight",
                        ));
                    }
                    Ok(())
                };
                let err = service_exec_pinned_checked(
                    &f.candidate,
                    PinnedServiceExecOptions {
                        run: &f.run,
                        service: "web",
                        expected_plan: &receipt.plan_id,
                        expected_container: &container_id,
                        expected_generation: &generation,
                        argv: &argv,
                        workdir: None,
                        timeout: Duration::from_secs(5),
                    },
                    &live,
                )
                .err()
                .expect("disconnect during exec create must fail before start");
                assert!(!err.code.is_empty());
            },
        );

        disconnect_driver.join().unwrap();
        stop_server.store(true, Ordering::SeqCst);
        let _ = server_thread.join();

        assert_eq!(
            exec_create_calls.load(Ordering::SeqCst),
            1,
            "POST /containers/{{id}}/exec should have run once"
        );
        assert_eq!(
            exec_start_calls.load(Ordering::SeqCst),
            0,
            "POST /exec/{{id}}/start must never fire after caller disconnects during create"
        );
    }

    #[test]
    fn verify_graph_using_fails_closed_on_undeclared_network_attachment() {
        let f = PortableFixture::new();
        let net_id = "1".repeat(64);
        let container_id = "2".repeat(64);
        let endpoint_id = "3".repeat(64);
        let mut receipt = base_receipt(&f, "ready-observed");
        receipt.namespace = "a".repeat(64);
        let net: Resource = serde_json::from_value(json!({
            "kind": "network",
            "key": "default",
            "name": format!("hkg-{}-network-0", f.run),
            "id": net_id,
            "image": null,
            "phase": "created",
        }))
        .unwrap();
        let mut web = container_resource(&f.run, "web", Some(&container_id), "started", None);
        web.name = format!("hkg-{}-container-0", f.run);
        web.networks = Some(vec!["default".into()]);
        web.loopback_ports = vec![LoopbackPort {
            host_port: 8787,
            target: 3000,
        }];
        receipt.readiness.insert("web".into(), Condition::Started);
        receipt
            .resources
            .insert("network:default".into(), net.clone());
        receipt
            .resources
            .insert("container:web".into(), web.clone());
        state::write(&f.root.join("state.json"), &receipt).unwrap();

        let inject_foreign_attachment = Arc::new(AtomicBool::new(false));
        let inject_foreign_e = Arc::clone(&inject_foreign_attachment);
        let net_labels = expected_labels(&receipt, &net);
        let net_name = net.name.clone();
        let net_id_e = net_id.clone();
        let container_id_e = container_id.clone();
        let endpoint_id_e = endpoint_id.clone();
        let mut base_container =
            inspected_container(&receipt, &web, &container_id, "running", true, false, "");
        base_container["State"]["StartedAt"] = json!("2026-09-17T00:00:00Z");
        base_container["HostConfig"]["NetworkMode"] = json!(net.name);
        base_container["NetworkSettings"] = json!({
            "Networks": {
                net.name.clone(): {
                    "NetworkID": net_id,
                    "EndpointID": endpoint_id,
                    "IPAddress": "172.18.0.2",
                }
            }
        });

        with_concurrent_provider(
            &f.candidate,
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_json());
                }
                if method == Method::GET && path == format!("/v1.53/networks/{net_id_e}") {
                    return Ok(json!({
                        "Id": net_id_e,
                        "Name": net_name,
                        "Driver": "bridge",
                        "Internal": true,
                        "Labels": net_labels,
                        "Containers": {
                            container_id_e.clone(): {
                                "EndpointID": endpoint_id_e,
                                "IPv4Address": "172.18.0.2/16",
                            }
                        }
                    }));
                }
                if method == Method::GET
                    && path == format!("/v1.53/containers/{container_id_e}/json")
                {
                    let mut container = base_container.clone();
                    if inject_foreign_e.load(Ordering::SeqCst) {
                        container["NetworkSettings"]["Networks"]["foreign"] = json!({
                            "NetworkID": "f".repeat(64),
                            "EndpointID": "e".repeat(64),
                            "IPAddress": "172.19.0.2",
                        });
                    }
                    return Ok(container);
                }
                panic!("unexpected {method} {path}");
            },
            |_, _, _| panic!("unexpected guest execute"),
            || {
                let engine = Engine::connect_cleanup(&f.candidate).unwrap();

                // 1. Valid recorded identities, labels, listener, and declared attachment pass.
                let verified = verify_graph_using(&f.candidate, &engine, &f.run).unwrap();
                assert_eq!(verified.receipt.run, f.run);

                // 2. Adding an undeclared foreign network attachment fails closed with
                //    `graph_endpoint_identity` even though all recorded resources and
                //    listeners remain valid.
                inject_foreign_attachment.store(true, Ordering::SeqCst);
                let err = verify_graph_using(&f.candidate, &engine, &f.run)
                    .err()
                    .expect("undeclared network attachment must fail closed");
                assert_eq!(err.code, "graph_endpoint_identity");
            },
        );
    }
}
