//! Foreground graph startup owner. Keys and child handles never enter receipts.
use super::*;
mod jobs;
mod rebind;
use crate::provider::guest_tool::{APPEND, PREPARE, PUBLISH};
use crate::provider::{
    host_endpoint::HostEndpoint,
    lifecycle::{RelayChild, RelayLaunch},
    relay_owner::{
        Context,
        managed::{ManagedOwner, ManagedSlot},
        publication::PinnedEndpoint,
    },
};
use base64::Engine as _;
pub use rebind::RefreshPolicy;
pub(super) fn require_dependency_rebind_complete(
    root: &Path,
    receipt: &Receipt,
) -> Result<(), CandidateError> {
    rebind::require_complete(root, receipt)
}

pub(super) fn require_dependency_rebind_recovery_complete(
    root: &Path,
    receipt: &Receipt,
    boot: &str,
) -> Result<(), CandidateError> {
    rebind::require_recovery_complete(root, receipt, boot)
}

pub(super) fn archive_dependency_rebind_after_cleanup(
    root: &Path,
    original: &Receipt,
    cleaned: &Receipt,
    boot: &str,
) -> Result<(), CandidateError> {
    rebind::archive_after_cleanup(root, original, cleaned, boot)
}

#[cfg(target_os = "macos")]
pub(super) fn dependency_rebind_boot(
    root: &Path,
    receipt: &Receipt,
) -> Result<Option<String>, CandidateError> {
    rebind::boot(root, receipt)
}

#[cfg(target_os = "macos")]
pub(super) fn archive_retired_dependency_rebind(
    root: &Path,
    original: &Receipt,
    cleaned: &Receipt,
    boot: &str,
    verify: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    rebind::archive::retired_completed(root, original, cleaned, boot, verify)
}

#[cfg(target_os = "macos")]
pub(super) fn retired_dependency_rebind_archive_complete(
    root: &Path,
    original: &Receipt,
    boot: &str,
) -> Result<bool, CandidateError> {
    rebind::archive::retired_archive_complete(root, original, boot)
}
use sha2::{Digest, Sha256};
use std::{io::Read, time::Instant};

/// One explicit host dependency for one service. The endpoint is a live captured
/// generation, not a port number or implicit host-gateway route.
#[derive(Clone)]
pub struct Dependency {
    pub service: String,
    pub binding: String,
    pub slot: u8,
    pub port: u16,
    pub aliases: Vec<String>,
    pub endpoint: HostEndpoint,
    /// An executable selection may follow its original stable supervisor. Fixed
    /// PID selections deliberately carry no refresh authority.
    pub refresh: Option<RefreshPolicy>,
}
/// Must outlive the graph using it. Drop revokes host grants and closes transport
/// handles; it does not claim guest processes were stopped or persistent data removed.
/// Call cleanup while the handle remains alive. Detached owner recovery is separate.
pub struct HostRelayRuntime {
    managed: ManagedOwner,
    context: Context,
    candidate: PathBuf,
    artifact: Vec<u8>,
    artifact_hash: String,
    dependencies: BTreeMap<(String, String), Dependency>,
    children: BTreeMap<(String, String), RelayChild>,
    templates: BTreeMap<String, Value>,
    job_targets: BTreeMap<String, Vec<crate::provider::relay_owner::Target>>,
    run: Option<String>,
    selected_run: Option<String>,
    control_generation: String,
    startup_cancelled: Option<fn() -> bool>,
    /// HACK-2759: a Compose one-off's output, attached right before its start.
    output_capture: OutputCapture,
    /// The foreground owner's requests served while the start loop runs.
    startup_requests: Option<std::cell::RefCell<Box<dyn StartupRequests>>>,
    /// `graph serve --report-started`: print the `graph_foreground_started` line
    /// when every service has started.
    report_started: bool,
    /// `--returned-at-started`: `up` returns at the started line, so a later failure
    /// is recorded as a failure after started (see
    /// [`super::Driver::returned_at_started`]). Never set without `report_started`.
    returned_at_started: bool,
    /// The started line was printed: from then on each service that becomes
    /// ready (goal met, publication done) gets its own `graph_foreground_service_ready` line.
    started_announced: bool,
    #[cfg(target_os = "macos")]
    pub(in crate::provider::graph) early_publications:
        Option<crate::provider::graph::foreground::publishers::EarlyPublications>,
    #[cfg(target_os = "macos")]
    pub(in crate::provider::graph) extension_input: Option<super::super::extend::Input>,
    /// Keyed digest of the private input this owner's services started with,
    /// for in-place restart only. Cleared when an append starts more services.
    #[cfg(target_os = "macos")]
    pub(in crate::provider::graph) managed_digest:
        Option<super::super::restart_in_place::ManagedDigest>,
    /// Sticky: a dependency rebind wrote its journal and did not complete. Its
    /// effects are unconfirmed, so automatic refresh must never try again.
    rebind_unconfirmed: bool,
    // Dropped after the managed listeners: only verified cleanup releases capacity.
    dependency_reservation: Option<super::super::dependency_slots::Reservation>,
}
/// A Compose one-off's output capture (HACK-2759): requested before the job's
/// start, attached right before it, and read on its own thread until the job exits.
pub(in crate::provider::graph) enum OutputCapture {
    None,
    Requested {
        service: String,
        deadline: std::time::Instant,
    },
    Attached(std::thread::JoinHandle<Result<crate::provider::engine::Capture, ()>>),
}
fn refused() -> CandidateError {
    error(
        "graph_startup",
        "Graph dependency startup is incomplete or its owned identity changed.",
    )
}
// Fixed stage codes identify refusal boundaries without serializing configuration.
fn stage_refused(code: &'static str) -> CandidateError {
    error(
        code,
        "Graph dependency startup validation failed; configuration values omitted.",
    )
}
/// An owned service failed while dependency relays were attached. The stage code
/// stays `graph_startup_application_failed`; the message and service name the
/// failed service (exit code, death or health) instead of a validation failure.
fn application_failed(
    name: &str,
    observation: Observation,
    probe: Option<&crate::provider::http_probe::HttpProbe>,
) -> CandidateError {
    probes::service_failure("graph_startup_application_failed", name, observation, probe)
}
// Fresh and restored graphs both provision a new container generation. Retained
// stopped/ready receipts cannot authorize listener attachment.
fn validate_start_phase(resource_phase: &str, graph_phase: &str) -> Result<(), CandidateError> {
    if resource_phase != "start-intent" || !matches!(graph_phase, "preparing" | "restoring") {
        return Err(stage_refused("graph_startup_started_phase"));
    }
    Ok(())
}
/// Upper bound for the engine to record a container's own exit after its relay
/// transport has already reported exit. A container still running after this
/// window has genuinely lost its listener.
const LISTENER_EXIT_SETTLE: Duration = Duration::from_secs(10);
const LISTENER_EXIT_POLL: Duration = Duration::from_millis(25);

/// The relay transport is never container-death evidence: when the service's
/// main process exits, the relay inside the container ends with it, but the
/// engine can record the container's own exit only afterwards, which can take
/// seconds on a loaded VM.
/// Re-inspect while the container still reports running, up to `deadline`, so a
/// completed initializer or a crashing service is classified by its own exit
/// instead of as a lost listener. Each inspection is read-only and checks
/// cancellation first; the last observation is returned either way.
fn settle_exited_transport(
    mut observed: Value,
    deadline: Instant,
    poll: Duration,
    mut inspect: impl FnMut() -> Result<Value, CandidateError>,
) -> Result<Value, CandidateError> {
    while observed["State"]["Running"] == true && Instant::now() < deadline {
        std::thread::sleep(poll.min(deadline.saturating_duration_since(Instant::now())));
        observed = inspect()?;
    }
    Ok(observed)
}
fn verify_exited_listener(
    condition: Option<&Condition>,
    observed: &Value,
) -> Result<(), CandidateError> {
    if condition == Some(&Condition::Completed)
        && observed["State"]["Running"] == false
        && observed["State"]["ExitCode"] == 0
        && observed["State"]["OOMKilled"] != true
    {
        return Ok(());
    }
    let code = if observed["State"]["Running"] == true {
        "graph_startup_running_listener_lost"
    } else if observed["State"]["OOMKilled"] == true {
        "graph_startup_listener_oom"
    } else {
        "graph_startup_listener_unexpected_exit"
    };
    Err(stage_refused(code))
}

// One classifier for live status and effectful verification. Only the caller's
// callback may retain evidence; a presentation observation cannot write it.
fn classify_exited_listener(
    receipt: &mut Receipt,
    name: &str,
    observed: &Value,
    observation: Observation,
    mut record: impl FnMut(
        &mut Receipt,
        &str,
        Observation,
        Option<CandidateError>,
    ) -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    if observation.failed() {
        record(receipt, name, observation, None)?;
        return Err(application_failed(
            name,
            observation,
            receipt.probes.get(name).map(|probe| &probe.config),
        ));
    }
    if let Err(error) = verify_exited_listener(receipt.readiness.get(name), observed) {
        if error.code == "graph_startup_listener_unexpected_exit"
            && observation == (Observation::Exited { code: 0 })
        {
            return record(receipt, name, observation, Some(error));
        }
        return Err(error);
    }
    Ok(())
}
fn verify_endpoint_generations(
    dependencies: &BTreeMap<(String, String), Dependency>,
    startup: &Startup,
) -> Result<(), CandidateError> {
    let mut generations = BTreeMap::new();
    for ((service, name), dependency) in dependencies {
        let selected = startup
            .services
            .get(service)
            .ok_or_else(|| stage_refused("graph_dependency_endpoint_changed"))?;
        let binding = selected
            .bindings
            .get(name)
            .ok_or_else(|| stage_refused("graph_dependency_endpoint_changed"))?;
        if binding.slot != dependency.slot
            || binding.port != dependency.port
            || binding.aliases != dependency.aliases
        {
            return Err(stage_refused("graph_dependency_endpoint_changed"));
        }
        // A completed job has no admitted relay or live endpoint obligation.
        // Its exact stopped container identity is verified separately below.
        if selected.phase == Phase::Completed {
            continue;
        }
        let generation = match generations.entry(dependency.slot) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => entry.insert(
                dependency
                    .endpoint
                    .fingerprint()
                    .map_err(|_| stage_refused("graph_dependency_endpoint_changed"))?,
            ),
        };
        if binding.endpoint_generation.as_deref() != Some(generation.as_str()) {
            return Err(stage_refused("graph_dependency_endpoint_changed"));
        }
    }
    Ok(())
}
fn completed_generation(
    receipt: &Receipt,
    boot: &str,
    resource: &Resource,
    observed: &Value,
    service: &Service,
) -> Result<[u8; 32], CandidateError> {
    if resource.kind != Kind::Container
        || receipt.readiness.get(&resource.key) != Some(&Condition::Completed)
        || !matches!(service.phase, Phase::Released | Phase::Completed)
        || observed["State"]["StartedAt"].as_str() != service.started_at.as_deref()
    {
        return Err(stage_refused("graph_dependency_completed_identity"));
    }
    host_relay::inspected_completed_generation(receipt, boot, resource, observed)
}
fn validate_routes<'a>(
    dependencies: impl Iterator<Item = &'a Dependency>,
    inputs: &project::inputs::ExecutionInputs,
) -> Result<(), CandidateError> {
    let mut selected: BTreeMap<&str, std::collections::BTreeSet<&str>> = BTreeMap::new();
    for dependency in dependencies {
        dependency_address(dependency.slot, &dependency.aliases)?;
        if !inputs.services.contains_key(&dependency.service) {
            return Err(dependency_hosts::refused());
        }
        let names = selected.entry(&dependency.service).or_default();
        for name in &dependency.aliases {
            if !names.insert(name) {
                return Err(dependency_hosts::refused());
            }
        }
    }
    for (service, values) in &inputs.services {
        if !values.extra_hosts.is_empty()
            && inputs
                .review
                .plan
                .services
                .get(service)
                .ok_or_else(dependency_hosts::refused)?
                .mounts
                .iter()
                .any(|mount| shadows_name_resolution(&mount.target))
        {
            return Err(dependency_hosts::refused());
        }
        let actual = selected.remove(service.as_str()).unwrap_or_default();
        let expected = values.extra_hosts.keys().map(String::as_str).collect();
        if actual != expected
            || values
                .extra_hosts
                .values()
                .any(|target| target != "host-gateway")
        {
            return Err(dependency_hosts::refused());
        }
    }
    Ok(())
}

fn matches_selected_run(selected: Option<&str>, run: &str) -> bool {
    selected.is_none_or(|selected| selected == run)
}
fn require_relay_admission(candidate: &Candidate, run: Option<&str>) -> Result<(), CandidateError> {
    if let Some(run) = run {
        super::super::acknowledged_publisher::require_no_pending_missing_lock(candidate, run)?;
        super::super::acknowledged_publisher::require_acknowledged_relay_complete(candidate, run)?;
    }
    Ok(())
}
fn relay_admission_gate(
    candidate: &Candidate,
    run: Option<&str>,
    deadline: Instant,
) -> Result<super::super::publication_gate::Guard, CandidateError> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(error(
                "provider_busy",
                "Relay publication admission expired before provider acquisition.",
            ));
        }
        match super::super::publication_gate::Guard::acquire(candidate) {
            Err(error) if error.code == "provider_busy" => {
                std::thread::sleep(remaining.min(Duration::from_millis(50)));
            }
            Err(error) => return Err(error),
            Ok(gate) => {
                require_relay_admission(candidate, run)?;
                return Ok(gate);
            }
        }
    }
}
pub(in crate::provider::graph) fn control_root(
    state_root: &Path,
    owner: &str,
    boot: Option<&str>,
    run: Option<&str>,
) -> Result<PathBuf, CandidateError> {
    control_root_generation(state_root, owner, boot, run, None)
}

/// Reconstruct only the directory bound by this exact receipt and boot.
pub(in crate::provider::graph) fn receipt_control_root(
    state_root: &Path,
    receipt: &Receipt,
    boot: &str,
) -> Result<PathBuf, CandidateError> {
    let startup = receipt.relay_startup.as_ref().ok_or_else(refused)?;
    control_root_generation(
        state_root,
        &receipt.owner,
        Some(boot),
        Some(&receipt.run),
        startup.control_generation.as_deref(),
    )
}

pub(in crate::provider::graph) fn process_control_generation(
    process: &crate::provider::identity::ProcessIdentity,
) -> Result<String, CandidateError> {
    let digest = Sha256::digest(
        serde_json::to_vec(&(
            "hack-graph-owner-process-v1",
            process.pid,
            process.start_micros,
            process.uid,
        ))
        .map_err(|_| refused())?,
    );
    Ok(format!("{:x}", crate::Hex(digest))[..32].to_owned())
}

pub(in crate::provider::graph) fn process_control_root(
    state_root: &Path,
    owner: &str,
    boot: &str,
    run: &str,
    process: &crate::provider::identity::ProcessIdentity,
) -> Result<PathBuf, CandidateError> {
    control_root_generation(
        state_root,
        owner,
        Some(boot),
        Some(run),
        Some(&process_control_generation(process)?),
    )
}

fn control_root_generation(
    state_root: &Path,
    owner: &str,
    boot: Option<&str>,
    run: Option<&str>,
    generation: Option<&str>,
) -> Result<PathBuf, CandidateError> {
    if generation.is_some_and(|value| !hex(value, 32)) {
        return Err(refused());
    }
    let identity = match run {
        Some(run) if hex(run, 32) => {
            json!(["hack-graph-owner-run-v1", state_root, owner, boot, run])
        }
        Some(_) => return Err(refused()),
        None => json!(["hack-graph-owner-v1", state_root, owner, boot]),
    };
    let identity = match generation {
        Some(generation) => json!(["hack-graph-owner-lifetime-v1", identity, generation]),
        None => identity,
    };
    let digest = format!(
        "{:x}",
        crate::Hex(Sha256::digest(
            serde_json::to_vec(&identity).map_err(|_| refused())?
        ))
    );
    Ok(PathBuf::from(format!(
        "/private/tmp/hkro-{}",
        &digest[..24]
    )))
}

impl HostRelayRuntime {
    /// Validate every declared name against explicit selected bindings before owner
    /// creation. Graph admission repeats this check against fresh executable inputs.
    pub fn validate_inputs(
        dependencies: &[Dependency],
        inputs: &project::inputs::ExecutionInputs,
    ) -> Result<(), CandidateError> {
        validate_routes(dependencies.iter(), inputs)
    }
    /// The caller supplies a reviewed Linux ARM64 static artifact and its pinned
    /// digest. This API does not infer provenance from a filename or select a build.
    pub fn new(
        candidate: &Candidate,
        artifact: &Path,
        expected_sha256: &str,
        dependencies: Vec<Dependency>,
    ) -> Result<Self, CandidateError> {
        Self::new_scoped(
            candidate,
            artifact,
            expected_sha256,
            dependencies,
            None,
            false,
            None,
        )
    }
    /// Run-scoped foreground owner identity. The selected run is validated before
    /// any artifact/provider effects and must match eventual graph admission.
    pub fn new_for_run(
        candidate: &Candidate,
        artifact: &Path,
        expected_sha256: &str,
        dependencies: Vec<Dependency>,
        run: &str,
    ) -> Result<Self, CandidateError> {
        Self::new_for_run_in_boot(
            candidate,
            artifact,
            expected_sha256,
            dependencies,
            run,
            false,
            None,
        )
    }
    /// Allocate physical dependency transports pool-wide. Selection slots remain
    /// logical groups in the reviewed plan; admitted receipts record their mapping.
    pub fn new_for_run_auto(
        candidate: &Candidate,
        artifact: &Path,
        expected_sha256: &str,
        dependencies: Vec<Dependency>,
        run: &str,
    ) -> Result<Self, CandidateError> {
        Self::new_for_run_in_boot(
            candidate,
            artifact,
            expected_sha256,
            dependencies,
            run,
            true,
            None,
        )
    }
    /// A supervised foreground graph can bind admission to the boot selected by
    /// its frontend. Reject a replacement under the provider lease before making
    /// a control directory or reserving dependency slots.
    pub fn new_for_run_in_boot(
        candidate: &Candidate,
        artifact: &Path,
        expected_sha256: &str,
        dependencies: Vec<Dependency>,
        run: &str,
        automatic_slots: bool,
        expected_boot: Option<&str>,
    ) -> Result<Self, CandidateError> {
        if !hex(run, 32) {
            return Err(refused());
        }
        Self::new_scoped(
            candidate,
            artifact,
            expected_sha256,
            dependencies,
            Some(run),
            automatic_slots,
            expected_boot,
        )
    }
    fn new_scoped(
        candidate: &Candidate,
        artifact: &Path,
        expected_sha256: &str,
        dependencies: Vec<Dependency>,
        selected_run: Option<&str>,
        automatic_slots: bool,
        expected_boot: Option<&str>,
    ) -> Result<Self, CandidateError> {
        if !hex(expected_sha256, 64)
            || dependencies.len() > crate::provider::relay_auth::MAX_LOGICAL_BINDINGS
        {
            return Err(stage_refused("graph_startup_input"));
        }
        let bytes = relay_artifact(artifact, expected_sha256, !dependencies.is_empty())?;
        // The CLI constructs this relay before acquiring its foreground run
        // lock. Fence pending retirement before any new listener or reservation,
        // in the recovery path's gate-before-Engine order. This local guard is
        // released before foreground admission takes the gate again.
        let admission_deadline = Instant::now() + Duration::from_secs(30);
        let publication_gate = relay_admission_gate(candidate, selected_run, admission_deadline)?;
        let engine = Engine::connect_until(candidate, admission_deadline, || false)?;
        // Ordinary ACK retirement also holds the Engine lease. It may have
        // changed the journals while this constructor waited for that lease.
        publication_gate.verify(candidate)?;
        require_relay_admission(candidate, selected_run)?;
        let owner = state::Owner::load(candidate)?;
        engine.guest().verify()?;
        if expected_boot.is_some_and(|boot| boot != engine.guest().boot_id()) {
            return Err(stage_refused("graph_startup_pool_boot"));
        }
        let context = host_relay::context(engine.guest().incarnation(), engine.guest().boot_id())?;
        let capacity = if dependencies.is_empty() {
            0
        } else {
            owner
                .dependency_sockets
                .ok_or_else(|| stage_refused("graph_startup_capacity"))?
                .slots
        };
        let mut selected = BTreeMap::new();
        let mut slots = BTreeMap::new();
        let mut refresh_policies = BTreeMap::new();
        let mut service_slots = std::collections::BTreeSet::new();
        let mut ports = std::collections::BTreeSet::new();
        let mut aliases = std::collections::BTreeSet::new();
        for dependency in dependencies {
            let address = dependency_address(dependency.slot, &dependency.aliases)?;
            let endpoint_generation = dependency.endpoint.generation()?;
            if dependency.service.is_empty()
                || (!automatic_slots && dependency.slot >= capacity)
                || dependency.port == 0
                || slots
                    .insert(dependency.slot, endpoint_generation)
                    .is_some_and(|prior| prior != endpoint_generation)
                || refresh_policies
                    .insert(dependency.slot, dependency.refresh.clone())
                    .is_some_and(|prior| prior != dependency.refresh)
                || !service_slots.insert((dependency.service.clone(), dependency.slot))
                || !binding_name(&dependency.binding)
                || !ports.insert((dependency.service.clone(), address, dependency.port))
                || !dependency
                    .aliases
                    .iter()
                    .all(|alias| aliases.insert((dependency.service.clone(), alias.clone())))
                || selected.contains_key(&(dependency.service.clone(), dependency.binding.clone()))
            {
                return Err(stage_refused("graph_startup_dependency_selection"));
            }
            selected.insert(
                (dependency.service.clone(), dependency.binding.clone()),
                dependency,
            );
        }
        // The native owner incarnation also lets pre-admission recovery locate
        // its directory before a Startup receipt exists. A replacement process
        // has a different birth time even when its PID was reused.
        let process = crate::provider::identity::observe(std::process::id() as i32)?;
        let control_generation = process_control_generation(&process)?;
        let control_root = control_root_generation(
            &candidate.state_root,
            &owner.token,
            owner.guest_boot_id.as_deref(),
            selected_run,
            Some(&control_generation),
        )?;
        let created = match fs::DirBuilder::new().mode(0o700).create(&control_root) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(error) => return Err(state::io(error)),
        };
        state::check_private_directory(&control_root)?;
        if created && let (Some(run), Some(boot)) = (selected_run, owner.guest_boot_id.as_deref()) {
            // A failed inventory write grants no later cleanup authority.
            let _ = super::super::host_root_retirement::record_relay(
                candidate,
                run,
                &control_root,
                &owner.token,
                boot,
                &process,
            );
        }
        let mut dependency_reservation = if let Some(run) = selected_run {
            super::super::dependency_slots::Reservation::reserve(
                candidate,
                &engine,
                run,
                &slots.keys().copied().collect(),
                automatic_slots,
            )?
        } else {
            super::super::dependency_slots::check_exact_available(
                candidate,
                &engine,
                &slots.keys().copied().collect(),
            )?;
            None
        };
        if let Some(reservation) = &dependency_reservation {
            let mapping = reservation.mapping();
            for dependency in selected.values_mut() {
                dependency.slot = *mapping.get(&dependency.slot).ok_or_else(refused)?;
            }
            slots = slots
                .into_iter()
                .map(|(logical, generation)| (mapping[&logical], generation))
                .collect();
        }
        let started = ManagedOwner::start(
            context,
            &control_root,
            slots
                .into_keys()
                .map(|slot| ManagedSlot {
                    slot,
                    path: owner.short_home.join(format!("dependency-{slot:02}.sock")),
                    canonical_parent: candidate.state_root.join("run/smolvm/home"),
                })
                .collect(),
        );
        let managed = match started {
            Ok(managed) => managed,
            Err(error) => {
                if let Some(reservation) = &mut dependency_reservation {
                    let _ = reservation.cancel_locked();
                }
                return Err(error);
            }
        };
        if let Some(reservation) = &mut dependency_reservation {
            if let Err(error) = reservation.bound() {
                drop(managed);
                let _ = reservation.cancel_locked();
                return Err(error);
            }
        }
        Ok(Self {
            managed,
            context,
            candidate: candidate.checkout.clone(),
            artifact: bytes,
            artifact_hash: expected_sha256.into(),
            dependencies: selected,
            children: BTreeMap::new(),
            templates: BTreeMap::new(),
            job_targets: BTreeMap::new(),
            run: None,
            selected_run: selected_run.map(str::to_owned),
            control_generation,
            startup_cancelled: None,
            output_capture: OutputCapture::None,
            startup_requests: None,
            report_started: false,
            returned_at_started: false,
            started_announced: false,
            #[cfg(target_os = "macos")]
            early_publications: None,
            #[cfg(target_os = "macos")]
            extension_input: None,
            #[cfg(target_os = "macos")]
            managed_digest: None,
            rebind_unconfirmed: false,
            dependency_reservation,
        })
    }
    /// Opt in to the `graph_foreground_started` line and the `started-observed`
    /// phase (`--report-started`), for this owner's first start only.
    pub fn report_started(&mut self, enabled: bool) {
        self.report_started = enabled;
    }
    /// `--returned-at-started` (only with `--report-started`): `up` returned at the
    /// started line, so a failure after it is recorded as one after started.
    pub fn returned_at_started(&mut self, enabled: bool) {
        self.returned_at_started = enabled;
    }

    #[cfg(target_os = "macos")]
    pub(in crate::provider::graph) fn remember_extensions(
        &mut self,
        configs: BTreeMap<String, Value>,
    ) {
        self.templates.extend(configs);
    }
    /// Serve the owner's transport between the start loop's operations (see
    /// [`StartupRequests`]); `None` once the attempt has returned.
    pub(in crate::provider::graph) fn set_startup_requests(
        &mut self,
        requests: Option<Box<dyn StartupRequests>>,
    ) {
        self.startup_requests = requests.map(std::cell::RefCell::new);
    }
    /// Armed only while the foreground initial startup runs, never during cleanup.
    /// Attach to `service`'s output right before its start (a Compose one-off).
    pub(in crate::provider::graph) fn capture_output_of(
        &mut self,
        service: &str,
        deadline: std::time::Instant,
    ) {
        self.output_capture = OutputCapture::Requested {
            service: service.to_owned(),
            deadline,
        };
    }
    /// The reader of the attached output, if the attach was opened.
    pub(in crate::provider::graph) fn take_output(
        &mut self,
    ) -> Option<std::thread::JoinHandle<Result<crate::provider::engine::Capture, ()>>> {
        match std::mem::replace(&mut self.output_capture, OutputCapture::None) {
            OutputCapture::Attached(reader) => Some(reader),
            _ => None,
        }
    }
    pub(in crate::provider::graph) fn set_startup_cancellation(
        &mut self,
        check: Option<fn() -> bool>,
    ) {
        self.startup_cancelled = check;
    }
    pub fn endpoint(&self) -> PinnedEndpoint {
        self.managed.endpoint()
    }
    /// Event-driven notification only; draining does not authorize replacement.
    pub fn dependency_notification_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.managed.notification_fd()
    }
    pub fn drain_dependency_notifications(&self) -> Result<bool, CandidateError> {
        self.managed.drain_notifications()
    }
    /// True once any dependency rebind reached its journal without completing.
    /// Callers that retry automatically must stop: the outcome is uncertain.
    pub fn dependency_rebind_unconfirmed(&self) -> bool {
        self.rebind_unconfirmed
    }
    /// Host PIDs of the currently admitted listeners that may follow a
    /// replacement (executable or owner-scoped selections). Fixed-PID
    /// selections carry no replacement authority and are omitted. This is a
    /// selection of what to watch for exit, never authority to refresh.
    #[cfg(target_os = "macos")]
    pub fn refreshable_listener_identities(
        &self,
    ) -> Vec<crate::provider::identity::ProcessIdentity> {
        let mut identities: Vec<_> = self
            .dependencies
            .values()
            .filter(|dependency| dependency.refresh.is_some())
            .map(|dependency| dependency.endpoint.process_identity())
            .collect();
        identities.sort_by_key(|identity| identity.pid);
        identities.dedup();
        identities
    }
    /// Stop only recorded listener generations, then use enrolled retirement and
    /// graph cleanup. A failed stop or uncertain journal remains retained.
    pub(in crate::provider::graph) fn admission_started(&self) -> bool {
        self.run.is_some()
    }
    /// Fresh private restore currently supports the control-only owner. Validate
    /// before any listener or graph effect; dependency startup is not replayable.
    pub(in crate::provider::graph) fn cleanup_for_restore(
        &mut self,
        candidate: &Candidate,
        expected_generation: &str,
        deadline: std::time::Instant,
    ) -> Result<Receipt, CandidateError> {
        if self.candidate != candidate.checkout
            || !self.dependencies.is_empty()
            || !self.children.is_empty()
        {
            return Err(refused());
        }
        self.managed.verify_alive()?;
        host_relay::cleanup_with_relay_expected(
            candidate,
            self.run.as_deref().ok_or_else(refused)?,
            false,
            &self.endpoint(),
            Some((expected_generation, deadline)),
        )
    }
    pub fn cleanup(
        &mut self,
        candidate: &Candidate,
        remove_data: bool,
    ) -> Result<Receipt, CandidateError> {
        if self.candidate != candidate.checkout {
            return Err(refused());
        }
        // Another project's start waiting on this stop names it (HACK-2724).
        let _stop = crate::provider::state::RecordProjectStop::begin();
        let run = self.run.clone().ok_or_else(refused)?;
        if crate::provider::graph::directory(candidate, &run)?
            .join("one-off.json")
            .symlink_metadata()
            .is_ok()
        {
            crate::provider::graph::one_off::runtime::finish(candidate, self, &run)?;
        }
        if let Some(receipt) = self.cleanup_incomplete_rebind(candidate, &run, remove_data)? {
            let _engine = Engine::connect_cleanup_wait(candidate)?;
            self.release_dependency_reservation()?;
            return Ok(receipt);
        }
        let engine = Engine::connect_cleanup_wait(candidate)?;
        let (before, root) = crate::provider::graph::load(candidate, &engine, &run)?;
        // Thaw paused containers under this same held lease BEFORE any
        // `stop_relay_listener` (`docker exec`) or guest cleanup effect.
        // Keep `before` untouched for `rebind::archive_after_cleanup`.
        let mut thawed = before.clone();
        if crate::provider::graph::sleep::needs_cleanup_thaw(&before) {
            crate::provider::graph::sleep::thaw_for_cleanup(
                &engine,
                &mut thawed,
                &root,
                false,
                &|| self.managed.verify_alive(),
            )?;
        }
        // Capture before stopping any listener. The next required cleanup
        // journal commit retains the evidence; there is no advisory disk write
        // that could strand state.pending and prevent stopping.
        // Keep the persisted generation unchanged for rebind archival.
        let mut captured = before.clone();
        let classified = if captured.startup_failure.is_some() {
            Ok(())
        } else {
            self.verify_listeners(
                &engine,
                &mut captured,
                None,
                |receipt, name, observation, failure| {
                    if receipt.startup_failure.is_none() {
                        startup_failure::record(receipt, name, observation)?;
                    }
                    failure.map_or(Ok(()), Err)
                },
            )
        };
        if classified.is_err() && captured.startup_failure.is_none() {
            startup_failure::unrecorded();
        }
        let boot = engine.guest().boot_id().to_owned();
        for name in self.children.keys().cloned().collect::<Vec<_>>() {
            let child = self.children.get_mut(&name).ok_or_else(refused)?;
            if let Err(err) = engine
                .guest()
                .stop_relay_listener(child, Duration::from_secs(10))
            {
                if !thawed.sleep_pending.is_empty()
                    && crate::provider::graph::sleep::thaw_paused_for_cleanup_retry(
                        &engine,
                        &thawed,
                        &|| self.managed.verify_alive(),
                    )?
                {
                    engine
                        .guest()
                        .stop_relay_listener(child, Duration::from_secs(10))?;
                } else {
                    return Err(err);
                }
            }
            self.children.remove(&name);
        }
        let receipt = host_relay::cleanup_with_relay_captured_with_engine(
            candidate,
            &engine,
            &run,
            remove_data,
            &self.endpoint(),
            None,
            captured.startup_failure,
        )?;
        self.children.clear();
        // `cleanup_with_relay_captured_with_engine` already verified `startup::verify_cleanup`
        // inside `inspect_cleanup_selected` under this continuously held `engine` lease.
        rebind::archive_after_cleanup(&root, &before, &receipt, &boot)?;
        self.release_dependency_reservation()?;
        drop(engine);
        Ok(receipt)
    }
    // Caller retains the provider lease after verified graph cleanup. Close the
    // authenticated owner and its exact socket inodes before freeing capacity.
    fn release_dependency_reservation(&mut self) -> Result<(), CandidateError> {
        if let Some(reservation) = &mut self.dependency_reservation {
            self.managed.shutdown()?;
            reservation.cancel_locked()?;
        }
        Ok(())
    }
    fn check(&self, engine: &impl Inspection, receipt: &Receipt) -> Result<(), CandidateError> {
        self.managed.verify_alive()?;
        let context = host_relay::context(engine.incarnation(), engine.boot_id()?)?;
        if context.runtime != self.context.runtime
            || context.boot != self.context.boot
            || receipt.owner != engine.incarnation()
            || !matches_selected_run(self.selected_run.as_deref(), &receipt.run)
            || self.run.as_deref() != Some(&receipt.run)
        {
            return Err(refused());
        }
        engine.verify()
    }
    /// The status caller supplies no persistence callback. Effects retain the
    /// original failure-recording boundary under their exclusive Engine lease.
    fn verify_with(
        &mut self,
        engine: &impl Inspection,
        receipt: &mut Receipt,
        root: &Path,
        record: impl FnMut(
            &mut Receipt,
            &str,
            Observation,
            Option<CandidateError>,
        ) -> Result<(), CandidateError>,
    ) -> Result<(), CandidateError> {
        self.check(engine, receipt)?;
        // `started-observed` is checked as the start it belongs to.
        let phase = super::super::start_phase(receipt);
        if matches!(phase, "preparing" | "restoring" | "ready-observed")
            || super::super::sleep::is_sleep_phase(phase)
        {
            rebind::require_complete(root, receipt)?;
        }
        if (matches!(phase, "preparing" | "restoring" | "ready-observed")
            || super::super::sleep::is_sleep_phase(phase))
            && !self.dependencies.is_empty()
        {
            verify_endpoint_generations(
                &self.dependencies,
                receipt
                    .relay_startup
                    .as_ref()
                    .ok_or_else(|| stage_refused("graph_dependency_endpoint_changed"))?,
            )?;
        }
        if let Some(startup) = &receipt.relay_startup {
            for (name, service) in &startup.services {
                if service.phase == Phase::Completed {
                    // Answer requests between whole inspections, never inside one.
                    startup_cancelled(self.startup_cancelled, self.startup_requests.as_ref())?;
                    let resource = receipt
                        .resources
                        .get(&format!("container:{name}"))
                        .ok_or_else(refused)?;
                    let observed =
                        inspect_resource(engine, receipt, resource)?.ok_or_else(refused)?;
                    completed_generation(receipt, engine.boot_id()?, resource, &observed, service)?;
                }
            }
        }
        self.verify_listeners(engine, receipt, self.startup_cancelled, record)
    }

    // Called before cleanup stops any child. Cleanup passes no cancellation
    // callback: cancellation requests stopping, not loss of exit evidence.
    fn verify_listeners(
        &mut self,
        engine: &impl Inspection,
        receipt: &mut Receipt,
        cancelled: Option<fn() -> bool>,
        mut record: impl FnMut(
            &mut Receipt,
            &str,
            Observation,
            Option<CandidateError>,
        ) -> Result<(), CandidateError>,
    ) -> Result<(), CandidateError> {
        // Cleanup passes no callback and so answers no requests either.
        let requests = cancelled.and(self.startup_requests.as_ref());
        for ((name, _), child) in &mut self.children {
            if child.poll_exit()?.is_some() {
                startup_cancelled(cancelled, requests)?;
                let resource = receipt
                    .resources
                    .get(&format!("container:{name}"))
                    .ok_or_else(refused)?;
                let observed = inspect_resource(engine, receipt, resource)?.ok_or_else(refused)?;
                let observed = settle_exited_transport(
                    observed,
                    Instant::now() + LISTENER_EXIT_SETTLE,
                    LISTENER_EXIT_POLL,
                    || {
                        startup_cancelled(cancelled, requests)?;
                        inspect_resource(engine, receipt, resource)?.ok_or_else(refused)
                    },
                )?;
                let observation = probes::observe(engine, receipt, name, &observed)?;
                classify_exited_listener(receipt, name, &observed, observation, &mut record)?;
            }
        }
        Ok(())
    }

    pub(in crate::provider::graph) fn check_readonly(
        &mut self,
        observer: &impl Inspection,
        receipt: &Receipt,
        root: &Path,
    ) -> Result<(), CandidateError> {
        self.verify_with(observer, &mut receipt.clone(), root, |_, _, _, failure| {
            failure.map_or(Ok(()), Err)
        })
    }

    /// Whether a foreground `refresh-dependencies` request for `receipt` is
    /// provably a no-op: no admitted host dependency bindings, no active
    /// one-off jobs, no pending extension or dependency rebind, and the run
    /// is in `ready-observed`. Callers that already verified the live owner
    /// via `owner-status` / `status_with_owner` may reuse its generation
    /// instead of taking a separate refresh roundtrip.
    pub(in crate::provider::graph) fn dependency_refresh_noop(
        &self,
        receipt: &Receipt,
        root: &Path,
    ) -> bool {
        self.job_targets.is_empty()
            && self.dependencies.is_empty()
            && receipt.phase == "ready-observed"
            && receipt.extending.is_empty()
            && receipt
                .relay_startup
                .as_ref()
                .is_some_and(|startup| startup.services.is_empty())
            && matches!(root.join("one-off.json").try_exists(), Ok(false))
            && require_dependency_rebind_complete(root, receipt).is_ok()
    }
}
/// The foreground owner's `graph_foreground_started` line, newline-terminated and
/// flushed, written only with `--report-started` (`enabled`); otherwise nothing.
fn report_all_started(
    enabled: bool,
    out: &mut impl std::io::Write,
    run: &str,
) -> Result<(), CandidateError> {
    if !enabled {
        return Ok(());
    }
    let line = serde_json::json!({
        "kind": "graph_foreground_started",
        "run": run,
        "phase": super::super::STARTED_OBSERVED,
    });
    serde_json::to_writer(&mut *out, &line).map_err(|_| refused())?;
    writeln!(out)
        .and_then(|()| out.flush())
        .map_err(|_| refused())
}

/// One service met its readiness goal after the started line (its publication, if
/// any, is done): `graph_foreground_service_ready`, newline-terminated and flushed.
fn report_service_ready(
    out: &mut impl std::io::Write,
    run: &str,
    service: &str,
) -> Result<(), CandidateError> {
    let line = serde_json::json!({
        "kind": "graph_foreground_service_ready",
        "run": run,
        "service": service,
    });
    serde_json::to_writer(&mut *out, &line).map_err(|_| refused())?;
    writeln!(out)
        .and_then(|()| out.flush())
        .map_err(|_| refused())
}

/// Requests the foreground owner answers while its start loop runs: the loop calls
/// [`StartupRequests::serve`] wherever it checks cancellation, between engine
/// operations and never inside one. Final verification serves them too, between its
/// per-service inspections, between its listener-exit polls (25 ms), and between
/// deferred publications, one whole service at a time, in settlement rounds
/// (100 ms apart). A request waits for at most one in-flight step: one engine request (the
/// engine transport's 40 s timeout, after a 3 s connect), or one service's
/// publication (inside its `ServiceReady` record or in settlement), bounded
/// by the start's own deadline. A stop never interrupts a publication: it takes
/// effect after the publication commits or is withdrawn.
pub(in crate::provider::graph) trait StartupRequests {
    /// Answer pending requests; true once a stop has been requested, which cancels the
    /// start so the owner takes its cleanup path with data retained.
    fn serve(&mut self) -> bool;
}

/// The start loop's cancellation: a TERM/INT or lost frontend (`check`), or a stop
/// requested on the owner's transport.
fn startup_cancelled(
    check: Option<fn() -> bool>,
    requests: Option<&std::cell::RefCell<Box<dyn StartupRequests>>>,
) -> Result<(), CandidateError> {
    let stopped = requests.is_some_and(|requests| requests.borrow_mut().serve());
    if stopped || check.is_some_and(|check| check()) {
        return Err(error(
            "graph_cancelled",
            "Foreground startup was cancelled; owned cleanup is required.",
        ));
    }
    Ok(())
}

/// Whether a service that met its goal gets its `graph_foreground_service_ready`
/// line: only after this owner printed the started line, and only while the run
/// is in `started-observed`, the window between that line and ready. A later
/// targeted start (`ready-observed`) or an in-owner restore (`restoring`)
/// through the same runtime prints none. Not `verify`: it runs on every pass.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn reports_service_ready(started_announced: bool, phase: &str) -> bool {
    started_announced && phase == super::super::STARTED_OBSERVED
}

/// Print the started line once per owner: the flag is cleared after the first
/// print, so a later start through the same driver (a redelivery restore after
/// ready) neither records `started-observed` nor prints the line again.
fn announce_started(
    armed: &mut bool,
    out: &mut impl std::io::Write,
    run: &str,
) -> Result<(), CandidateError> {
    report_all_started(std::mem::take(armed), out, run)
}

impl Driver for HostRelayRuntime {
    fn before_start(
        &mut self,
        engine: &Engine<'_>,
        service: &str,
        id: &str,
    ) -> Result<(), CandidateError> {
        if let OutputCapture::Requested {
            service: wanted,
            deadline,
        } = &self.output_capture
        {
            if wanted == service {
                let deadline = *deadline;
                // Opening the attach is bounded on its own and watches the start
                // loop's cancellation; `deadline` only bounds the output reader.
                let (check, requests) = (self.startup_cancelled, self.startup_requests.as_ref());
                let reader = engine
                    .attach_output(id, deadline, &|| {
                        startup_cancelled(check, requests).is_err()
                    })
                    .map_err(|error| startup_cancelled(check, requests).err().unwrap_or(error))?;
                self.output_capture = OutputCapture::Attached(reader);
            }
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    fn resume_publications(&mut self, receipt: &Receipt, services: &BTreeSet<String>) {
        if let Some(publications) = &mut self.early_publications {
            publications.resume(receipt, services);
        }
    }

    #[cfg(target_os = "macos")]
    fn service_ready_leased(
        &mut self,
        engine: &Engine<'_>,
        receipt: &Receipt,
        service: &str,
        container_id: &str,
    ) -> Result<(), CandidateError> {
        if let Some(publications) = &mut self.early_publications {
            let (check, requests) = (self.startup_cancelled, self.startup_requests.as_ref());
            publications.publish(engine, receipt, service, container_id, || {
                startup_cancelled(check, requests)
            })?;
        }
        if reports_service_ready(self.started_announced, &receipt.phase) {
            // Best effort, like the routes-added notice: the frontend may be gone,
            // and the line is progress only, so a failed write never fails the start.
            let _ = report_service_ready(&mut std::io::stdout().lock(), &receipt.run, service);
        }
        Ok(())
    }

    fn admission_started(&self) -> bool {
        self.run.is_some()
    }
    fn reports_started(&self) -> bool {
        self.report_started
    }
    fn returned_at_started(&self) -> bool {
        self.returned_at_started
    }
    fn all_started(&mut self, run: &str) -> Result<(), CandidateError> {
        let armed = self.report_started;
        announce_started(&mut self.report_started, &mut std::io::stdout().lock(), run)?;
        self.started_announced |= armed;
        Ok(())
    }

    fn process_services(&self) -> std::collections::BTreeSet<String> {
        self.dependencies
            .keys()
            .map(|(service, _)| service.clone())
            .collect()
    }

    fn check_cancelled(&self) -> Result<(), CandidateError> {
        startup_cancelled(self.startup_cancelled, self.startup_requests.as_ref())
    }

    fn validate_inputs(
        &self,
        inputs: &project::inputs::ExecutionInputs,
    ) -> Result<(), CandidateError> {
        validate_routes(self.dependencies.values(), inputs)
    }
    fn verify(
        &mut self,
        engine: &Engine<'_>,
        receipt: &mut Receipt,
        root: &Path,
    ) -> Result<(), CandidateError> {
        self.verify_with(
            engine,
            receipt,
            root,
            |receipt, name, observation, failure| {
                if let Some(error) = failure {
                    return Err(startup_failure::preserve_listener_error(
                        root,
                        receipt,
                        name,
                        observation,
                        error,
                    ));
                }
                startup_failure::record(receipt, name, observation)?;
                state::write(&root.join("state.json"), receipt)
            },
        )?;
        #[cfg(target_os = "macos")]
        if let Some(publications) = &mut self.early_publications {
            // Answer requests before each deferred service's publication.
            let (check, requests) = (self.startup_cancelled, self.startup_requests.as_ref());
            publications.settle(engine, receipt, || startup_cancelled(check, requests))?;
        }
        Ok(())
    }

    fn prepare(
        &mut self,
        engine: &Engine<'_>,
        receipt: &mut Receipt,
        root: &Path,
        configs: &mut BTreeMap<String, Value>,
    ) -> Result<(), CandidateError> {
        if self.run.is_some()
            || receipt.relay_startup.is_some()
            || !matches_selected_run(self.selected_run.as_deref(), &receipt.run)
        {
            return Err(stage_refused("graph_startup_prepare_state"));
        }
        if let Some(reservation) = &mut self.dependency_reservation {
            reservation.admitted();
        }
        let mut services: BTreeMap<String, Service> = BTreeMap::new();
        for ((name, binding), dependency) in &self.dependencies {
            let config = configs
                .get(name)
                .ok_or_else(|| stage_refused("graph_startup_service_config"))?;
            launcher::validate(config)
                .map_err(super::super::process_refusals::Refused::into_error)?;
            if config["HostConfig"]["Init"] != true {
                return Err(stage_refused("graph_startup_init"));
            }
            if !services.contains_key(name) {
                let mut random = [0u8; 16];
                fs::File::open("/dev/urandom")
                    .and_then(|mut f| f.read_exact(&mut random))
                    .map_err(state::io)?;
                services.insert(
                    name.clone(),
                    Service {
                        generation: random.iter().map(|b| format!("{b:02x}")).collect(),
                        bindings: BTreeMap::new(),
                        phase: Phase::Prepared,
                        started_at: None,
                    },
                );
            }
            services.get_mut(name).ok_or_else(refused)?.bindings.insert(
                binding.clone(),
                Binding {
                    slot: dependency.slot,
                    endpoint_generation: Some(dependency.endpoint.fingerprint()?),
                    port: dependency.port,
                    aliases: dependency.aliases.clone(),
                    process: None,
                },
            );
        }
        receipt.relay_startup = Some(Startup {
            control_only: self.dependencies.is_empty(),
            guest_root: None,
            control_root: self.endpoint().runtime_root().into(),
            control_generation: Some(self.control_generation.clone()),
            artifact: self.artifact_hash.clone(),
            services,
        });
        if !receipt
            .relay_startup
            .as_ref()
            .ok_or_else(refused)?
            .valid(receipt)
        {
            return Err(stage_refused("graph_startup_binding_validation"));
        }
        self.templates = configs.clone();
        self.run = Some(receipt.run.clone());
        self.check(engine, receipt)?;
        if self.dependencies.is_empty() {
            if !engine.is_fixture_active() {
                // `cleanup::absent` is strictly read-only on the guest and independent of
                // the host receipt write; overlap it with the host fsync while preserving
                // exact commit -> cancellation -> absence error precedence.
                let (save_res, absent_res) = std::thread::scope(|scope| {
                    let absent_handle = scope.spawn(|| cleanup::absent(engine, receipt));
                    let save_res = state::write(&root.join("state.json"), receipt);
                    let absent_res = absent_handle.join().unwrap_or_else(|_| {
                        Err(error(
                            "graph_startup_cleanup",
                            "Guest startup absence worker panicked.",
                        ))
                    });
                    (save_res, absent_res)
                });
                save_res?;
                self.check_cancelled()?;
                return absent_res;
            }
            state::write(&root.join("state.json"), receipt)?;
            // Cancellation is safe only after this graph has a durable cleanup owner.
            self.check_cancelled()?;
            return cleanup::absent(engine, receipt);
        }
        state::write(&root.join("state.json"), receipt)?;
        // Cancellation is safe only after this graph has a durable cleanup owner.
        self.check_cancelled()?;
        let identity = engine
            .guest()
            .execute(PREPARE, &[&receipt.run, &receipt.owner], None)?;
        let (device, inode) = identity.trim_end().split_once(':').ok_or_else(refused)?;
        let identity = (
            device.parse::<u64>().map_err(|_| refused())?,
            inode.parse::<u64>().map_err(|_| refused())?,
        );
        if identity.1 == 0 {
            return Err(refused());
        }
        receipt
            .relay_startup
            .as_mut()
            .ok_or_else(refused)?
            .guest_root = Some(identity);
        state::write(&root.join("state.json"), receipt)?;
        for (index, chunk) in self.artifact.chunks(24 * 1024).enumerate() {
            self.check_cancelled()?;
            let offset = (index * 24 * 1024).to_string();
            engine.guest().execute(
                APPEND,
                &[&receipt.run, &offset],
                Some(&base64::engine::general_purpose::STANDARD.encode(chunk)),
            )?;
        }
        self.check_cancelled()?;
        engine
            .guest()
            .execute(PUBLISH, &[&receipt.run, &self.artifact_hash], None)?;
        for service in receipt
            .relay_startup
            .as_ref()
            .ok_or_else(refused)?
            .services
            .values()
        {
            self.check_cancelled()?;
            engine
                .guest()
                .execute(GATE, &[&receipt.run, &service.generation], None)?;
        }
        Ok(())
    }
    fn started(
        &mut self,
        engine: &Engine<'_>,
        receipt: &mut Receipt,
        root: &Path,
        config: &Value,
        service: &str,
    ) -> Result<(), CandidateError> {
        let dependencies: Vec<_> = self
            .dependencies
            .iter()
            .filter(|((name, _), _)| name == service)
            .map(|((_, binding), dependency)| (binding.clone(), dependency.endpoint.clone()))
            .collect();
        if dependencies.is_empty() {
            return Ok(());
        }
        self.check(engine, receipt)?;
        let resource = receipt
            .resources
            .get(&format!("container:{service}"))
            .ok_or_else(refused)?
            .clone();
        validate_start_phase(&resource.phase, &receipt.phase)?;
        let observed = inspect_resource(engine, receipt, &resource)?.ok_or_else(refused)?;
        let generation = host_relay::inspected_generation(
            receipt,
            engine.guest().boot_id(),
            &resource,
            &observed,
        )?;
        let selected = receipt
            .relay_startup
            .as_mut()
            .and_then(|s| s.services.get_mut(service))
            .ok_or_else(refused)?;
        if selected.phase != Phase::Prepared {
            return Err(refused());
        }
        engine
            .guest()
            .execute(HELD, &[&receipt.run, &selected.generation], None)?;
        selected.phase = Phase::ProvisionIntent;
        selected.started_at = Some(
            observed["State"]["StartedAt"]
                .as_str()
                .ok_or_else(refused)?
                .into(),
        );
        let selected = selected.clone();
        state::write(&root.join("state.json"), receipt)?;
        let scope = host_relay::graph_scope(self.context, &receipt.run)?;
        let mut targets = Vec::new();
        let result = (|| {
            let (uid, gid) = launcher::identity(config)?;
            for (name, endpoint) in dependencies {
                let binding = selected.bindings.get(&name).ok_or_else(refused)?;
                if binding.endpoint_generation.as_deref() != Some(endpoint.fingerprint()?.as_str())
                {
                    return Err(refused());
                }
                let identity = host_relay::named_binding_identity(generation, &name, binding)?;
                let grant = self
                    .managed
                    .register(scope, identity, binding.slot, endpoint)?;
                targets.push(grant.target);
                let child = engine.guest().launch_relay_listener(
                    RelayLaunch {
                        container: resource.id.as_deref().ok_or_else(refused)?,
                        uid,
                        gid,
                        slot: binding.slot,
                        port: binding.port,
                        address: dependency_address(binding.slot, &binding.aliases)?,
                    },
                    grant.credential.into_private_input()?,
                )?;
                let key = (service.to_owned(), name.clone());
                self.children.insert(key.clone(), child);
                let deadline = Instant::now() + Duration::from_secs(8);
                let process = loop {
                    self.check(engine, receipt)?;
                    let child = self.children.get_mut(&key).ok_or_else(refused)?;
                    if let Some(process) = child.poll_ready()? {
                        break process;
                    }
                    if Instant::now() >= deadline || child.poll_exit()?.is_some() {
                        return Err(refused());
                    }
                    std::thread::sleep(Duration::from_millis(5));
                };
                let observed = inspect_resource(engine, receipt, &resource)?.ok_or_else(refused)?;
                if host_relay::inspected_generation(
                    receipt,
                    engine.guest().boot_id(),
                    &resource,
                    &observed,
                )? != generation
                {
                    return Err(refused());
                }
                receipt
                    .relay_startup
                    .as_mut()
                    .and_then(|s| s.services.get_mut(service))
                    .and_then(|s| s.bindings.get_mut(&name))
                    .ok_or_else(refused)?
                    .process = Some(process);
                state::write(&root.join("state.json"), receipt)?;
            }
            // Earlier listeners must still be live when the final binding is ready.
            for name in selected.bindings.keys() {
                if self
                    .children
                    .get_mut(&(service.into(), name.clone()))
                    .ok_or_else(refused)?
                    .poll_exit()?
                    .is_some()
                {
                    return Err(refused());
                }
            }
            let persisted = receipt
                .relay_startup
                .as_mut()
                .and_then(|s| s.services.get_mut(service))
                .ok_or_else(refused)?;
            if !persisted.all_provisioned() {
                return Err(refused());
            }
            persisted.phase = Phase::Provisioned;
            state::write(&root.join("state.json"), receipt)?;
            self.check(engine, receipt)?;
            engine
                .guest()
                .execute(RELEASE, &[&receipt.run, &selected.generation], None)?;
            receipt
                .relay_startup
                .as_mut()
                .and_then(|s| s.services.get_mut(service))
                .ok_or_else(refused)?
                .phase = Phase::Released;
            state::write(&root.join("state.json"), receipt)
        })();
        if service.starts_with("job-") {
            self.job_targets.insert(service.into(), targets.clone());
        }
        if result.is_err() {
            // Try every selected retirement even if an earlier retirement refuses.
            let mut failure = None;
            for target in targets {
                if let Err(error) = self.managed.retire(target) {
                    failure.get_or_insert(error);
                }
            }
            if let Some(error) = failure {
                return Err(error);
            }
        }
        result
    }
}
// Arguments are validated receipt IDs/digests. Artifact chunks are non-secret.
const GATE: &str = r#"
root="/storage/hack-graph-startup/$1"
test ! -L "$root"; test "$(stat -c %u:%g:%a "$root")" = 0:0:700
test ! -e "$root/$2"; test ! -L "$root/$2"
mkdir -m 555 "$root/$2"
sync -f "$root"
"#;
const HELD: &str = r#"
root="/storage/hack-graph-startup/$1/$2"
test ! -L "$root"; test "$(stat -c %u:%g:%a "$root")" = 0:0:555
test ! -e "$root/release"; test ! -L "$root/release"
test ! -e "$root/pending"; test ! -L "$root/pending"
"#;
const RELEASE: &str = r#"
root="/storage/hack-graph-startup/$1/$2"
test ! -L "$root"; test "$(stat -c %u:%g:%a "$root")" = 0:0:555
test ! -e "$root/release"; test ! -L "$root/release"
test ! -e "$root/pending"; test ! -L "$root/pending"
(umask 077; set -C; printf '%s\n' "$2" > "$root/pending")
chmod 444 "$root/pending"; sync -f "$root/pending"
mv "$root/pending" "$root/release"; sync -f "$root"
"#;

fn relay_artifact(
    artifact: &Path,
    expected_sha256: &str,
    required: bool,
) -> Result<Vec<u8>, CandidateError> {
    if required {
        Ok(
            crate::provider::guest_tool::Artifact::read(artifact, expected_sha256)?
                .bytes()
                .to_vec(),
        )
    } else {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod route_tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    #[test]
    fn status_and_cleanup_classify_the_same_exit_without_a_status_write() {
        let fixture = super::super::super::tests::Fixture::new();
        let root = &fixture.0;
        let original: Receipt = serde_json::from_value(json!({"version":1,"run":"a".repeat(32),"owner":"b".repeat(32),"namespace":"c".repeat(64),"plan_id":"d".repeat(64),"phase":"ready-observed","readiness":{"web":"started"},"resources":{"container:web":{"key":"web","kind":"container","name":format!("hkg-{}-container-0", "a".repeat(32)),"id":"e".repeat(64),"phase":"started","image":format!("sha256:{}", "f".repeat(64))}}})).unwrap();
        state::write(&root.join("state.json"), &original).unwrap();
        let bytes = fs::read(root.join("state.json")).unwrap();
        for code in [0, 7] {
            let observed = json!({"State":{"Running":false,"ExitCode":code,"OOMKilled":false}});
            let observation = Observation::Exited { code };
            let mut status = original.clone();
            let live_error = classify_exited_listener(
                &mut status,
                "web",
                &observed,
                observation,
                |_, _, _, error| error.map_or(Ok(()), Err),
            )
            .unwrap_err();
            assert!(status.startup_failure.is_none());
            assert_eq!(fs::read(root.join("state.json")).unwrap(), bytes);
            let mut cleanup = original.clone();
            let captured_error = classify_exited_listener(
                &mut cleanup,
                "web",
                &observed,
                observation,
                |receipt, service, observation, error| {
                    startup_failure::record(receipt, service, observation)?;
                    error.map_or(Ok(()), Err)
                },
            )
            .unwrap_err();
            assert_eq!(live_error.code, captured_error.code);
            assert_eq!(cleanup.startup_failure.unwrap().observation, observation);
            // Cleanup capture also has no standalone persistence step that
            // could strand state.pending before the required cleanup commit.
            assert_eq!(fs::read(root.join("state.json")).unwrap(), bytes);
            assert!(!root.join("state.pending").exists());
        }
        let mut completed = original;
        completed
            .readiness
            .insert("web".into(), Condition::Completed);
        classify_exited_listener(
            &mut completed,
            "web",
            &json!({"State":{"Running":false,"ExitCode":0,"OOMKilled":false}}),
            Observation::Exited { code: 0 },
            |_, _, _, _| panic!("successful completion is not failure evidence"),
        )
        .unwrap();
    }
    #[test]
    fn dependency_free_constructor_skips_artifact_but_required_artifact_uses_fixed_refusal() {
        let fixture = super::super::super::tests::Fixture::new();
        let absent = fixture.0.join("absent-guest-artifact");
        assert_eq!(
            relay_artifact(&absent, &"a".repeat(64), false).unwrap(),
            Vec::<u8>::new()
        );
        assert_eq!(
            relay_artifact(&absent, &"a".repeat(64), true)
                .unwrap_err()
                .code,
            "guest_tool_artifact"
        );
        assert!(!absent.exists());
    }
    #[test]
    fn transport_exit_waits_for_the_container_to_record_its_own_exit() {
        // A quick-exit initializer: its relay transport ends first, and the
        // engine still reports the container running for a few inspections.
        let running = json!({"State":{"Running":true,"ExitCode":0,"OOMKilled":false}});
        let exited = json!({"State":{"Running":false,"ExitCode":0,"OOMKilled":false}});
        let mut inspections = 0;
        let settled = settle_exited_transport(
            running.clone(),
            Instant::now() + Duration::from_secs(30),
            Duration::from_millis(1),
            || {
                inspections += 1;
                Ok(if inspections < 3 {
                    running.clone()
                } else {
                    exited.clone()
                })
            },
        )
        .unwrap();
        assert_eq!(inspections, 3);
        verify_exited_listener(Some(&Condition::Completed), &settled).unwrap();
        // Without settling, the same first observation is a lost listener.
        assert_eq!(
            verify_exited_listener(Some(&Condition::Completed), &running)
                .unwrap_err()
                .code,
            "graph_startup_running_listener_lost"
        );
        // A crashing service is classified by its own exit, not as lost.
        let crashed = json!({"State":{"Running":false,"ExitCode":3,"OOMKilled":false}});
        let settled = settle_exited_transport(
            running.clone(),
            Instant::now() + Duration::from_secs(30),
            Duration::from_millis(1),
            || Ok(crashed.clone()),
        )
        .unwrap();
        assert_eq!(settled["State"]["ExitCode"], 3);
    }
    #[test]
    fn transport_exit_with_a_container_that_keeps_running_is_still_lost() {
        let running = json!({"State":{"Running":true,"ExitCode":0,"OOMKilled":false}});
        let mut inspections = 0;
        let started = Instant::now();
        let settled = settle_exited_transport(
            running.clone(),
            Instant::now() + Duration::from_millis(60),
            Duration::from_millis(5),
            || {
                inspections += 1;
                Ok(running.clone())
            },
        )
        .unwrap();
        assert!(inspections >= 1);
        assert!(started.elapsed() >= Duration::from_millis(60));
        assert_eq!(
            verify_exited_listener(Some(&Condition::Completed), &settled)
                .unwrap_err()
                .code,
            "graph_startup_running_listener_lost"
        );
        // An already exited container is never re-inspected.
        let exited = json!({"State":{"Running":false,"ExitCode":0,"OOMKilled":false}});
        let settled = settle_exited_transport(
            exited.clone(),
            Instant::now() + Duration::from_secs(30),
            Duration::from_millis(1),
            || panic!("an exited container needs no further inspection"),
        )
        .unwrap();
        assert_eq!(settled, exited);
        // Cancellation and inspection refusals stop the wait.
        let refused = settle_exited_transport(
            running,
            Instant::now() + Duration::from_secs(30),
            Duration::from_millis(1),
            || Err(error("graph_cancelled", "cancelled")),
        )
        .unwrap_err();
        assert_eq!(refused.code, "graph_cancelled");
    }
    #[test]
    fn exited_listener_accepts_only_successful_completed_service() {
        let exited = json!({"State":{"Running":false,"ExitCode":0,"OOMKilled":false}});
        verify_exited_listener(Some(&Condition::Completed), &exited).unwrap();
        assert_eq!(
            verify_exited_listener(Some(&Condition::Started), &exited)
                .unwrap_err()
                .code,
            "graph_startup_listener_unexpected_exit"
        );
        assert_eq!(
            verify_exited_listener(Some(&Condition::Healthy), &exited)
                .unwrap_err()
                .code,
            "graph_startup_listener_unexpected_exit"
        );
        let running = json!({"State":{"Running":true,"ExitCode":0,"OOMKilled":false}});
        assert_eq!(
            verify_exited_listener(Some(&Condition::Completed), &running)
                .unwrap_err()
                .code,
            "graph_startup_running_listener_lost"
        );
        let oom = json!({"State":{"Running":false,"ExitCode":137,"OOMKilled":true}});
        assert_eq!(
            verify_exited_listener(Some(&Condition::Completed), &oom)
                .unwrap_err()
                .code,
            "graph_startup_listener_oom"
        );
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn released_dependency_detects_host_listener_rotation_without_adopting_it() {
        use std::{net::TcpListener, thread};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let endpoint = HostEndpoint::capture(std::process::id() as i32, address.port()).unwrap();
        let pinned = endpoint.fingerprint().unwrap();
        let key = ("web".to_owned(), "content".to_owned());
        let mut dependencies = BTreeMap::from([(
            key,
            Dependency {
                service: "web".into(),
                binding: "content".into(),
                slot: 0,
                port: 8443,
                aliases: vec!["content.example".into()],
                endpoint,
                refresh: None,
            },
        )]);
        let startup = Startup {
            control_generation: None,
            control_only: false,
            guest_root: Some((1, 1)),
            control_root: PathBuf::from("/tmp/fixture-control"),
            artifact: "a".repeat(64),
            services: BTreeMap::from([(
                "web".into(),
                Service {
                    generation: "b".repeat(32),
                    bindings: BTreeMap::from([(
                        "content".into(),
                        Binding {
                            slot: 0,
                            endpoint_generation: Some(pinned.clone()),
                            port: 8443,
                            aliases: vec!["content.example".into()],
                            process: None,
                        },
                    )]),
                    phase: Phase::Released,
                    started_at: Some("fixture-start".into()),
                },
            )]),
        };
        verify_endpoint_generations(&dependencies, &startup).unwrap();

        drop(listener);
        let deadline = Instant::now() + Duration::from_millis(250);
        let replacement = loop {
            match TcpListener::bind(address) {
                Ok(replacement) => break replacement,
                Err(error)
                    if error.kind() == std::io::ErrorKind::AddrInUse
                        && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("replacement listener could not bind: {error}"),
            }
        };
        let current = HostEndpoint::capture(std::process::id() as i32, address.port()).unwrap();
        assert_ne!(current.fingerprint().unwrap(), pinned);
        assert_eq!(
            verify_endpoint_generations(&dependencies, &startup)
                .unwrap_err()
                .code,
            "graph_dependency_endpoint_changed"
        );
        dependencies.values_mut().next().unwrap().endpoint = current;
        assert_eq!(
            verify_endpoint_generations(&dependencies, &startup)
                .unwrap_err()
                .code,
            "graph_dependency_endpoint_changed"
        );
        drop(replacement);
    }
    #[test]
    fn restored_dependency_container_accepts_only_new_start_intent() {
        validate_start_phase("start-intent", "preparing").unwrap();
        validate_start_phase("start-intent", "restoring").unwrap();
        for phase in [
            "ready-observed",
            "stopped-data-retained",
            "removed",
            "failed-retained",
        ] {
            assert_eq!(
                validate_start_phase("start-intent", phase)
                    .unwrap_err()
                    .code,
                "graph_startup_started_phase"
            );
        }
        for phase in ["reserved", "created", "running", "removed"] {
            assert!(validate_start_phase(phase, "restoring").is_err());
        }
    }
    #[test]
    fn invalid_constructor_input_has_fixed_stage_code_before_effects() {
        let fixture = super::super::super::tests::Fixture::new();
        let failure = HostRelayRuntime::new(
            &Candidate::discover(&fixture.0).unwrap(),
            Path::new("/unread-artifact"),
            "invalid",
            Vec::new(),
        )
        .err()
        .expect("invalid digest refused");
        assert_eq!(failure.code, "graph_startup_input");
    }
    #[test]
    fn pending_relay_retirement_refuses_both_constructors_before_provider_effects() {
        let fixture = super::super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&fixture.0).unwrap();
        let run = "a".repeat(32);
        let root = super::super::super::directory(&candidate, &run).unwrap();
        state::private_directory(&root).unwrap();
        let retained = root.join("retained-sentinel");
        fs::write(&retained, b"retained data").unwrap();
        let before = fs::symlink_metadata(&retained).unwrap();
        for phase in ["intent", "complete"] {
            let pending = root.join(format!(
                "acknowledged-relay-retirement-{}-{phase}.pending",
                "c".repeat(64)
            ));
            fs::write(&pending, b"interrupted retirement").unwrap();
            for automatic in [false, true] {
                let result = if automatic {
                    HostRelayRuntime::new_for_run_auto(
                        &candidate,
                        Path::new("/unread-artifact"),
                        &"b".repeat(64),
                        Vec::new(),
                        &run,
                    )
                } else {
                    HostRelayRuntime::new_for_run(
                        &candidate,
                        Path::new("/unread-artifact"),
                        &"b".repeat(64),
                        Vec::new(),
                        &run,
                    )
                };
                assert_eq!(
                    result.err().expect("pending retirement refused").code,
                    "graph_acknowledged_relay_retirement"
                );
                assert!(!candidate.state_root.join("run/smolvm").exists());
                assert_eq!(fs::read(&pending).unwrap(), b"interrupted retirement");
                assert_eq!(fs::read(&retained).unwrap(), b"retained data");
                let after = fs::symlink_metadata(&retained).unwrap();
                assert_eq!((before.dev(), before.ino()), (after.dev(), after.ino()));
                // Failure releases the constructor gate; no owner escapes and
                // ordinary foreground publication can acquire it afterward.
                super::super::super::publication_gate::Guard::acquire(&candidate).unwrap();
            }
            fs::remove_file(pending).unwrap();
        }
    }
    #[test]
    fn relay_admission_waits_for_gate_release_without_provider_effects() {
        let fixture = super::super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&fixture.0).unwrap();
        let gate = super::super::super::publication_gate::Guard::acquire(&candidate).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                drop(gate);
            });
            let acquired = relay_admission_gate(&candidate, Some(&"a".repeat(32)), deadline)
                .expect("released publication gate admitted");
            acquired.verify(&candidate).unwrap();
            assert!(!candidate.state_root.join("run/smolvm").exists());
        });
        super::super::super::publication_gate::Guard::acquire(&candidate).unwrap();
    }
    #[test]
    fn relay_admission_gate_timeout_has_no_provider_effects_or_deadline_renewal() {
        let fixture = super::super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&fixture.0).unwrap();
        let gate = super::super::super::publication_gate::Guard::acquire(&candidate).unwrap();
        let deadline = Instant::now() + Duration::from_millis(20);
        let failure = relay_admission_gate(&candidate, None, deadline)
            .err()
            .expect("held publication gate expired");
        assert_eq!(failure.code, "provider_busy");
        assert!(Instant::now() >= deadline);
        assert!(!candidate.state_root.join("run/smolvm").exists());
        gate.verify(&candidate).unwrap();
        drop(gate);
        assert_eq!(
            relay_admission_gate(&candidate, None, deadline)
                .err()
                .expect("expired original deadline remains expired")
                .code,
            "provider_busy"
        );
    }
    #[test]
    fn declared_aliases_must_be_bound_exactly_before_owner_creation() {
        let fixture = super::super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&fixture.0).unwrap();
        let project = fixture.0.join("project");
        fs::create_dir(&project).unwrap();
        fs::write(
            project.join("compose.yaml"),
            serde_json::to_vec(&json!({"services":{"web":{
                "image":format!("sha256:{}", "a".repeat(64)),"network_mode":"none","read_only":true,
                "extra_hosts":["one.example:host-gateway","two.example:host-gateway"]
            }}}))
            .unwrap(),
        )
        .unwrap();
        let options = || project::PlanOptions {
            branch: None,
            project: &project,
            compose_file: Path::new("compose.yaml"),
            profiles: &[],
        };
        let plan = project::plan(&candidate, options()).unwrap();
        let inputs =
            project::inputs::compile(&candidate, options(), &plan.plan_id, &BTreeMap::new())
                .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = HostEndpoint::capture(
            std::process::id() as i32,
            listener.local_addr().unwrap().port(),
        )
        .unwrap();
        let mut dependencies = vec![
            Dependency {
                service: "web".into(),
                binding: "one".into(),
                slot: 0,
                port: 443,
                aliases: vec!["one.example".into()],
                endpoint: endpoint.clone(),
                refresh: None,
            },
            Dependency {
                service: "web".into(),
                binding: "two".into(),
                slot: 1,
                port: 443,
                aliases: vec!["two.example".into()],
                endpoint,
                refresh: None,
            },
        ];
        HostRelayRuntime::validate_inputs(&dependencies, &inputs).unwrap();
        let mut inputs = inputs;
        for target in [
            "/etc",
            "/etc/hosts",
            "/etc/nsswitch.conf",
            "/etc/hosts/child",
            "/etc/nsswitch.conf/child",
        ] {
            inputs.review.plan.services.get_mut("web").unwrap().mounts = vec![project::MountPlan {
                subpath: None,
                kind: "bind".into(),
                source: "source".into(),
                target: target.into(),
                read_only: true,
                source_policy: "fixture".into(),
            }];
            assert_eq!(
                HostRelayRuntime::validate_inputs(&dependencies, &inputs)
                    .unwrap_err()
                    .code,
                "graph_dependency_hosts"
            );
        }
        inputs.review.plan.services.get_mut("web").unwrap().mounts[0].target =
            "/etc/hosts-backup".into();
        HostRelayRuntime::validate_inputs(&dependencies, &inputs).unwrap();
        inputs
            .review
            .plan
            .services
            .get_mut("web")
            .unwrap()
            .mounts
            .clear();
        assert!(HostRelayRuntime::validate_inputs(&dependencies[..1], &inputs).is_err());
        dependencies[1].aliases = vec!["one.example".into()];
        assert!(HostRelayRuntime::validate_inputs(&dependencies, &inputs).is_err());
        dependencies[1].aliases = vec!["unrequested.example".into()];
        assert!(HostRelayRuntime::validate_inputs(&dependencies, &inputs).is_err());
        dependencies[1].service = "unrequested".into();
        assert!(HostRelayRuntime::validate_inputs(&dependencies, &inputs).is_err());
        assert!(!candidate.state_root.exists());
    }
}

#[cfg(test)]
mod all_started_tests {
    use super::*;
    #[test]
    fn the_started_line_is_printed_only_with_report_started() {
        let run = "a".repeat(32);
        let mut out = Vec::new();
        report_all_started(false, &mut out, &run).unwrap();
        assert!(out.is_empty(), "printed without --report-started");
        report_all_started(true, &mut out, &run).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.ends_with('\n') && text.matches('\n').count() == 1);
        let line: Value = serde_json::from_str(text.trim_end()).unwrap();
        assert_eq!(
            line,
            json!({"kind": "graph_foreground_started", "run": run, "phase": "started-observed"})
        );
    }
    #[test]
    fn a_service_ready_after_started_is_one_line_naming_the_service() {
        let run = "a".repeat(32);
        let mut out = Vec::new();
        report_service_ready(&mut out, &run, "slow").unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.ends_with('\n') && text.matches('\n').count() == 1);
        let line: Value = serde_json::from_str(text.trim_end()).unwrap();
        assert_eq!(
            line,
            json!({"kind": "graph_foreground_service_ready", "run": run, "service": "slow"})
        );
    }
    #[test]
    fn service_ready_lines_belong_to_the_started_window_only() {
        assert!(reports_service_ready(true, "started-observed"));
        // Without --report-started, or before the started line.
        assert!(!reports_service_ready(false, "started-observed"));
        assert!(!reports_service_ready(false, "preparing"));
        // After ready: a targeted start, or an in-owner restore.
        assert!(!reports_service_ready(true, "ready-observed"));
        assert!(!reports_service_ready(true, "restoring"));
    }
    #[test]
    fn a_redelivery_restore_after_ready_neither_reports_nor_prints_again() {
        // The owner's driver is reused for a redelivery restore: the first start
        // disarms it, so the second start reports nothing.
        let run = "a".repeat(32);
        let mut armed = true;
        let mut out = Vec::new();
        announce_started(&mut armed, &mut out, &run).unwrap();
        assert!(!armed, "still armed after the first start");
        announce_started(&mut armed, &mut out, &run).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text.matches("graph_foreground_started").count(),
            1,
            "{text}"
        );
    }
}

#[cfg(test)]
mod application_failure_tests {
    use super::*;
    #[test]
    fn an_application_failure_names_the_service_not_dependency_validation() {
        let error = application_failed("deps", Observation::Exited { code: 3 }, None);
        assert_eq!(error.code, "graph_startup_application_failed");
        assert_eq!(error.service.as_deref(), Some("deps"));
        let message = error.message.to_string();
        assert!(message.contains("deps exited with code 3"), "{message}");
        assert!(!message.contains("validation"), "{message}");
        let dead = application_failed("deps", Observation::Dead, None);
        assert!(dead.message.to_string().contains("dead or OOM-killed"));
        // An invalid service identifier is never echoed as the service.
        assert_eq!(
            application_failed("bad name", Observation::Dead, None).service,
            None
        );
    }
}

#[cfg(test)]
mod owner_scope_tests {
    use super::*;
    use crate::owned_tmp_root::OwnedTmpRoot;
    #[test]
    fn restored_owner_stops_without_replaying_legacy_pending_coordinator() {
        use crate::provider::relay_owner::lifecycle_intent::Coordinator;
        let state = std::env::temp_dir().join(format!("owner-restore-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&state).unwrap();
        let run = "a".repeat(32);
        let owner = "b".repeat(32);
        let context = super::super::super::host_relay::context(&owner, "boot").unwrap();
        let graph = super::super::super::host_relay::graph_scope(context, &run).unwrap();
        let old_root =
            OwnedTmpRoot::new(control_root(&state, &owner, Some("boot"), Some(&run)).unwrap());
        state::private_directory(&old_root).unwrap();
        let mut old_owner = ManagedOwner::start(context, &old_root, vec![]).unwrap();
        let endpoint = old_owner.endpoint();
        let mut pending =
            Coordinator::begin_graph_enrolled(&endpoint, graph, [4; 32], None, |_| Ok(())).unwrap();
        pending
            .prepare_graph(&endpoint, Duration::from_secs(2))
            .unwrap();
        assert!(
            pending
                .execute::<()>([4; 32], || Err(CandidateError::new(
                    "publisher_stop_uncertain",
                    "legacy publisher exited before stop"
                )))
                .is_err()
        );
        drop(pending);
        old_owner.shutdown().unwrap();
        let bytes = fs::read(old_root.join("relay-lifecycle/state.json")).unwrap();
        let process = crate::provider::identity::observe(std::process::id() as i32).unwrap();
        let fresh_root = OwnedTmpRoot::new(
            process_control_root(&state, &owner, "boot", &run, &process).unwrap(),
        );
        assert_ne!(*fresh_root, *old_root);
        let mut replacement = process.clone();
        replacement.executable = "/fixture/renamed-runtime".into();
        // owner-root: path-only
        assert_eq!(
            *fresh_root,
            process_control_root(&state, &owner, "boot", &run, &replacement).unwrap()
        );
        replacement.start_micros += 1;
        // owner-root: path-only
        assert_ne!(
            *fresh_root,
            process_control_root(&state, &owner, "boot", &run, &replacement).unwrap()
        );
        state::private_directory(&fresh_root).unwrap();
        let mut fresh = ManagedOwner::start(context, &fresh_root, vec![]).unwrap();
        let endpoint = fresh.endpoint();
        let mut stop =
            Coordinator::begin_graph_enrolled(&endpoint, graph, [5; 32], None, |_| Ok(())).unwrap();
        stop.prepare_graph(&endpoint, Duration::from_secs(2))
            .unwrap();
        let compute = state.join("compute-running");
        fs::write(&compute, b"running").unwrap();
        stop.execute([5; 32], || fs::remove_file(&compute).map_err(state::io))
            .unwrap();
        stop.confirm([5; 32], || {
            assert!(!compute.exists());
            Ok([6; 32])
        })
        .unwrap();
        stop.acknowledge().unwrap();
        drop(stop);
        fresh.shutdown().unwrap();
        assert_eq!(
            fs::read(old_root.join("relay-lifecycle/state.json")).unwrap(),
            bytes
        );
        drop(old_root);
        drop(fresh_root);
        fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn scoped_identity_binds_run_owner_boot_and_candidate() {
        let state = Path::new("/candidate/.hack-local");
        let run = "a".repeat(32);
        // Identity only: these roots are computed, never created.
        // owner-root: path-only
        let root = control_root(state, "owner", Some("boot"), Some(&run)).unwrap();
        // owner-root: path-only
        for other in [
            control_root(state, "owner", Some("boot"), Some(&"b".repeat(32))).unwrap(),
            control_root(state, "other", Some("boot"), Some(&run)).unwrap(),
            control_root(state, "owner", Some("other"), Some(&run)).unwrap(),
            control_root(Path::new("/other"), "owner", Some("boot"), Some(&run)).unwrap(),
            control_root(state, "owner", Some("boot"), None).unwrap(),
        ] {
            assert_ne!(root, other);
        }
        // owner-root: path-only
        assert!(control_root(state, "owner", Some("boot"), Some("bad")).is_err());
        assert!(matches_selected_run(Some(&run), &run));
        assert!(!matches_selected_run(Some(&run), &"b".repeat(32)));
        assert!(matches_selected_run(None, &run));
    }
    #[test]
    fn legacy_absent_boot_preserves_null_serialization() {
        let state = Path::new("/candidate/.hack-local");
        let digest = format!(
            "{:x}",
            crate::Hex(Sha256::digest(
                serde_json::to_vec(&json!(["hack-graph-owner-v1", state, "owner", null])).unwrap()
            ))
        );
        // owner-root: path-only
        assert_eq!(
            control_root(state, "owner", None, None).unwrap(),
            PathBuf::from(format!("/private/tmp/hkro-{}", &digest[..24]))
        );
        // owner-root: path-only
        assert_ne!(
            control_root(state, "owner", None, None).unwrap(),
            control_root(state, "owner", Some("boot"), None).unwrap()
        );
    }

    #[test]
    fn legacy_identity_is_byte_for_byte_unchanged() {
        let state = Path::new("/candidate/.hack-local");
        let digest = format!(
            "{:x}",
            crate::Hex(Sha256::digest(
                serde_json::to_vec(&json!(["hack-graph-owner-v1", state, "owner", "boot"]))
                    .unwrap()
            ))
        );
        // owner-root: path-only
        assert_eq!(
            control_root(state, "owner", Some("boot"), None).unwrap(),
            PathBuf::from(format!("/private/tmp/hkro-{}", &digest[..24]))
        );
    }
}

#[cfg(test)]
mod startup_request_tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};
    /// Answers every check; reports a stop from its `stop_at`-th call on.
    struct Requests {
        served: Rc<Cell<u32>>,
        stop_at: u32,
    }
    impl StartupRequests for Requests {
        fn serve(&mut self) -> bool {
            self.served.set(self.served.get() + 1);
            self.served.get() >= self.stop_at
        }
    }
    #[test]
    fn every_cancellation_check_serves_requests_and_a_stop_cancels() {
        let served = Rc::new(Cell::new(0));
        let requests: std::cell::RefCell<Box<dyn StartupRequests>> =
            std::cell::RefCell::new(Box::new(Requests {
                served: Rc::clone(&served),
                stop_at: 3,
            }));
        assert!(startup_cancelled(None, Some(&requests)).is_ok());
        assert!(startup_cancelled(Some(|| false), Some(&requests)).is_ok());
        let stopped = startup_cancelled(Some(|| false), Some(&requests)).unwrap_err();
        assert_eq!(stopped.code, "graph_cancelled");
        assert_eq!(served.get(), 3);
        // Without a transport only the signal check applies.
        assert!(startup_cancelled(Some(|| false), None).is_ok());
        assert_eq!(
            startup_cancelled(Some(|| true), None).unwrap_err().code,
            "graph_cancelled"
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod sleep_cleanup_tests {
    use super::*;
    use crate::provider::{
        Profile, artifact, engine::fixture::with_provider, lifecycle::RelayChild,
        state as provider_state,
    };
    use base64::engine::general_purpose::STANDARD;
    use std::{
        io::{Read, Write},
        net::Ipv4Addr,
        os::unix::{fs::PermissionsExt, net::UnixListener},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };

    const TEST_BOOT: &str = "a1234567-1234-4123-8123-a12345678901";

    struct TestEnv {
        home: PathBuf,
        alias: (PathBuf, PathBuf),
        agent_sock: PathBuf,
        candidate: Candidate,
        owner: String,
    }

    impl TestEnv {
        fn new(label: &str) -> Self {
            let home = std::env::temp_dir().join(format!(
                "{label}-{}-{}",
                std::process::id(),
                crate::node::now()
            ));
            fs::create_dir_all(&home).unwrap();
            fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
            let home = fs::canonicalize(&home).unwrap();
            let candidate = Candidate::discover(&home).unwrap();
            let mut owner = provider_state::Owner::create_with_project_share(
                &candidate,
                Profile::Research,
                None,
                Default::default(),
                None,
                None,
            )
            .unwrap();
            let short_home = owner.short_home.clone();
            let alias = (short_home, candidate.state_root.join("run/smolvm/home"));
            owner.phase = "running".into();
            owner.guest_boot_id = Some(TEST_BOOT.into());
            owner.save(&candidate).unwrap();
            let data_dir = owner.data_dir();
            fs::create_dir_all(&data_dir).unwrap();
            fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o700)).unwrap();
            let agent_sock = data_dir.join("agent.sock");
            drop(provider_state::Lock::acquire(&candidate.state_root.join("run/smolvm")).unwrap());
            let token = owner.token.clone();
            Self {
                home,
                alias,
                agent_sock,
                candidate,
                owner: token,
            }
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            if fs::read_link(&self.alias.0).is_ok_and(|target| target == self.alias.1) {
                let _ = fs::remove_file(&self.alias.0);
            }
            let _ = fs::remove_dir_all(&self.home);
        }
    }

    fn version_reply() -> Value {
        json!({
            "Version": artifact::ENGINE_VERSION,
            "Os": "linux",
            "Arch": "arm64",
            "ApiVersion": "1.53",
        })
    }

    fn make_sleeping_relay_setup(
        env: &TestEnv,
        run: &str,
        container_id: &str,
    ) -> (HostRelayRuntime, Receipt, PathBuf) {
        let mut runtime = HostRelayRuntime::new_for_run_in_boot(
            &env.candidate,
            Path::new("/unused-relay-artifact"),
            &"0".repeat(64),
            vec![],
            run,
            false,
            Some(TEST_BOOT),
        )
        .unwrap();
        runtime.run = Some(run.to_owned());
        runtime.children.insert(
            ("web".into(), "host-db".into()),
            RelayChild::test_attached(
                container_id,
                &env.owner,
                TEST_BOOT,
                0,
                Ipv4Addr::LOCALHOST,
                5432,
            ),
        );

        let image = format!("sha256:{}", "9".repeat(64));
        let mut resources = BTreeMap::new();
        resources.insert(
            "container:web".into(),
            Resource {
                kind: Kind::Container,
                key: "web".into(),
                name: format!("hkg-{run}-container-0"),
                phase: "started".into(),
                id: Some(container_id.to_owned()),
                image: Some(image),
                cache: None,
                cache_provenance: None,
                disposable_caches: Vec::new(),
                outbound: false,
                networks: None,
                routing: None,
                loopback_ports: Vec::new(),
                restart_policy: None,
                cleanup_observed_create: false,
                amd64_emulation: None,
            },
        );
        let control_root = control_root_generation(
            &env.candidate.state_root,
            &env.owner,
            Some(TEST_BOOT),
            Some(run),
            Some(&runtime.control_generation),
        )
        .unwrap();
        let receipt = Receipt {
            started_from: None,
            extending: BTreeSet::new(),
            sleep_pending: BTreeSet::new(),
            wake_pending: BTreeSet::new(),
            startup_failure: None,
            normalized_input: None,
            input_plan_id: None,
            relay_startup: Some(Startup {
                control_only: true,
                guest_root: None,
                control_root,
                control_generation: Some(runtime.control_generation.clone()),
                artifact: "0".repeat(64),
                services: BTreeMap::new(),
            }),
            relay_cleanup: None,
            probes: BTreeMap::new(),
            version: 1,
            run: run.to_owned(),
            owner: env.owner.clone(),
            namespace: "a".repeat(64),
            plan_id: "b".repeat(64),
            phase: "sleeping".into(),
            environment_attached: false,
            initializer_cache_release: BTreeMap::new(),
            source: None,
            readiness: BTreeMap::from([("web".into(), Condition::Started)]),
            resources,
        };
        let root = env.candidate.state_root.join("run/graphs").join(run);
        state::private_directory(&env.candidate.state_root.join("run")).unwrap();
        state::private_directory(&env.candidate.state_root.join("run/graphs")).unwrap();
        state::private_directory(&root).unwrap();
        state::write(&root.join("state.json"), &receipt).unwrap();
        (runtime, receipt, root)
    }

    fn container_json(receipt: &Receipt, running: bool, paused: bool) -> Value {
        let resource = &receipt.resources["container:web"];
        let id = resource.id.as_deref().unwrap();
        let lbls = super::super::super::expected_labels(receipt, resource);
        let status = if paused {
            "paused"
        } else if running {
            "running"
        } else {
            "exited"
        };
        json!({
            "Id": id,
            "Name": format!("/{}", resource.name),
            "Image": resource.image,
            "Config": {
                "Labels": lbls,
                "StopTimeout": 10,
                "StopSignal": "SIGTERM",
            },
            "HostConfig": {
                "Memory": 0,
                "NanoCpus": 0,
                "RestartPolicy": { "Name": "no", "MaximumRetryCount": 0 },
            },
            "State": {
                "Status": status,
                "Running": running,
                "Paused": paused,
                "Restarting": false,
                "OOMKilled": false,
                "Dead": false,
                "Pid": if running { 42 } else { 0 },
                "ExitCode": 0,
                "StartedAt": "2026-01-01T00:00:00Z",
            }
        })
    }

    fn spawn_mock_agent_server(
        sock_path: PathBuf,
        events: Arc<Mutex<Vec<String>>>,
        paused_flag: Arc<AtomicBool>,
        receipt_path: PathBuf,
        expected_calls: usize,
    ) -> std::thread::JoinHandle<()> {
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();
        fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600)).unwrap();
        std::thread::spawn(move || {
            for _ in 0..expected_calls {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut header = [0u8; 4];
                stream.read_exact(&mut header).unwrap();
                let len = u32::from_be_bytes(header) as usize;
                let mut body = vec![0u8; len];
                stream.read_exact(&mut body).unwrap();
                assert!(
                    !paused_flag.load(Ordering::SeqCst),
                    "stop_relay_listener must NEVER execute while container is still paused"
                );
                let on_disk: Receipt = state::read(&receipt_path).unwrap();
                assert!(
                    matches!(
                        on_disk.phase.as_str(),
                        "wake-intent" | "reconciled-cleanup-only" | "cleanup-intent"
                    ),
                    "wake-intent, reconciled-cleanup-only, or cleanup-intent must already be durable before stop_relay_listener (saw {})",
                    on_disk.phase
                );
                events.lock().unwrap().push("stop_relay_listener".into());
                let response = json!({
                    "status": "completed",
                    "exit_code": 0,
                    "stdout": STANDARD.encode("relay-guest-absent-v1\n"),
                    "stderr": "",
                });
                let encoded = serde_json::to_vec(&response).unwrap();
                stream
                    .write_all(&(encoded.len() as u32).to_be_bytes())
                    .unwrap();
                stream.write_all(&encoded).unwrap();
            }
        })
    }

    #[test]
    fn sleeping_host_relay_cleanup_thaws_before_stopping_relay_listener_and_containers() {
        let env = TestEnv::new("hack-relay-sleep-clean");
        let run = "11223344556677889900aabbccddeeff";
        let web_id = "e".repeat(64);
        let root = env.candidate.state_root.join("run/graphs").join(run);

        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let paused = Arc::new(AtomicBool::new(true));
        let present = Arc::new(AtomicBool::new(true));
        let running = Arc::new(AtomicBool::new(true));
        let sock_path = env.agent_sock.clone();
        let agent = spawn_mock_agent_server(
            sock_path,
            Arc::clone(&events),
            Arc::clone(&paused),
            root.join("state.json"),
            1,
        );

        let events_req = Arc::clone(&events);
        let paused_req = Arc::clone(&paused);
        let present_req = Arc::clone(&present);
        let running_req = Arc::clone(&running);
        let web_id_req = web_id.clone();
        let web_name_req = format!("hkg-{run}-container-0");
        let root_req = root.clone();

        let ((cleaned, remaining_children), _writes) = with_provider(
            &env.candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET
                    && (path == format!("/v1.53/containers/{web_id_req}/json")
                        || path == format!("/v1.53/containers/{web_name_req}/json"))
                {
                    if !present_req.load(Ordering::SeqCst) {
                        return Err(CandidateError::new("engine_not_found", "removed"));
                    }
                    let receipt_req: Receipt = state::read(&root_req.join("state.json")).unwrap();
                    return Ok(container_json(
                        &receipt_req,
                        running_req.load(Ordering::SeqCst),
                        paused_req.load(Ordering::SeqCst),
                    ));
                }
                if method == Method::POST
                    && path == format!("/v1.53/containers/{web_id_req}/unpause")
                {
                    let on_disk: Receipt = state::read(&root_req.join("state.json")).unwrap();
                    assert_eq!(on_disk.phase, "wake-intent");
                    events_req.lock().unwrap().push("unpause".into());
                    paused_req.store(false, Ordering::SeqCst);
                    running_req.store(false, Ordering::SeqCst);
                    return Ok(Value::Null);
                }
                if method == Method::DELETE
                    && path == format!("/v1.53/containers/{web_id_req}?v=true")
                {
                    let on_disk: Receipt = state::read(&root_req.join("state.json")).unwrap();
                    assert_eq!(on_disk.phase, "cleanup-intent");
                    events_req.lock().unwrap().push("delete".into());
                    present_req.store(false, Ordering::SeqCst);
                    return Ok(Value::Null);
                }
                panic!("unexpected request {method} {path}");
            },
            |script, _, _| {
                if script.contains("startup-absent-v1") {
                    "startup-absent-v1\n".into()
                } else {
                    super::super::super::STORAGE_BARRIER_DONE.into()
                }
            },
            || {
                let (mut runtime, _receipt, _root) = make_sleeping_relay_setup(&env, run, &web_id);
                let cleaned = runtime.cleanup(&env.candidate, false).unwrap();
                (cleaned, runtime.children.len())
            },
        );

        agent.join().unwrap();
        assert_eq!(cleaned.phase, "stopped-data-retained");
        assert_eq!(remaining_children, 0);
        assert_eq!(
            *events.lock().unwrap(),
            vec!["unpause", "stop_relay_listener", "delete"]
        );
    }

    #[test]
    fn sleeping_host_relay_cleanup_survives_kill_during_thaw_without_stopping_relay_on_paused_container()
     {
        let env = TestEnv::new("hack-relay-sleep-kill");
        let run = "ffeeddccbbaa00998877665544332211";
        let web_id = "f".repeat(64);
        let root = env.candidate.state_root.join("run/graphs").join(run);

        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let paused = Arc::new(AtomicBool::new(true));
        let present = Arc::new(AtomicBool::new(true));
        let running = Arc::new(AtomicBool::new(true));
        let fail_first_unpause = Arc::new(AtomicBool::new(true));
        let sock_path = env.agent_sock.clone();
        // Expect exactly 1 agent.sock call across BOTH attempts (only the second succeeds).
        let agent = spawn_mock_agent_server(
            sock_path,
            Arc::clone(&events),
            Arc::clone(&paused),
            root.join("state.json"),
            1,
        );

        let events_req = Arc::clone(&events);
        let paused_req = Arc::clone(&paused);
        let present_req = Arc::clone(&present);
        let running_req = Arc::clone(&running);
        let fail_first_req = Arc::clone(&fail_first_unpause);
        let web_id_req = web_id.clone();
        let web_name_req = format!("hkg-{run}-container-0");
        let root_req = root.clone();

        let (cleaned, _writes) = with_provider(
            &env.candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET
                    && (path == format!("/v1.53/containers/{web_id_req}/json")
                        || path == format!("/v1.53/containers/{web_name_req}/json"))
                {
                    if !present_req.load(Ordering::SeqCst) {
                        return Err(CandidateError::new("engine_not_found", "removed"));
                    }
                    let receipt_req: Receipt = state::read(&root_req.join("state.json")).unwrap();
                    return Ok(container_json(
                        &receipt_req,
                        running_req.load(Ordering::SeqCst),
                        paused_req.load(Ordering::SeqCst),
                    ));
                }
                if method == Method::POST
                    && path == format!("/v1.53/containers/{web_id_req}/unpause")
                {
                    if fail_first_req.swap(false, Ordering::SeqCst) {
                        return Err(CandidateError::new("engine_transport", "killed mid-thaw"));
                    }
                    events_req.lock().unwrap().push("unpause".into());
                    paused_req.store(false, Ordering::SeqCst);
                    running_req.store(false, Ordering::SeqCst);
                    return Ok(Value::Null);
                }
                if method == Method::DELETE
                    && path == format!("/v1.53/containers/{web_id_req}?v=true")
                {
                    events_req.lock().unwrap().push("delete".into());
                    present_req.store(false, Ordering::SeqCst);
                    return Ok(Value::Null);
                }
                panic!("unexpected request {method} {path}");
            },
            |script, _, _| {
                if script.contains("startup-absent-v1") {
                    "startup-absent-v1\n".into()
                } else {
                    super::super::super::STORAGE_BARRIER_DONE.into()
                }
            },
            || {
                let (mut runtime, _receipt, root_dir) =
                    make_sleeping_relay_setup(&env, run, &web_id);
                // Attempt 1: transport disconnect during POST /unpause (simulates kill during thaw).
                let err = runtime.cleanup(&env.candidate, false).unwrap_err();
                assert_eq!(err.code, "engine_transport");
                assert!(
                    events.lock().unwrap().is_empty(),
                    "stop_relay_listener must not run when thaw fails"
                );
                let retained: Receipt = state::read(&root_dir.join("state.json")).unwrap();
                assert_eq!(retained.phase, "wake-intent");
                assert_eq!(runtime.children.len(), 1);

                // Attempt 2: recovery resumes from wake-intent, thaws, then stops relay and deletes.
                runtime.cleanup(&env.candidate, false).unwrap()
            },
        );
        agent.join().unwrap();
        assert_eq!(cleaned.phase, "stopped-data-retained");
        assert_eq!(
            *events.lock().unwrap(),
            vec!["unpause", "stop_relay_listener", "delete"]
        );

        // Also verify that if the managed owner dies before thaw, thaw_for_cleanup's fence
        // stops cleanup BEFORE any unpause or stop_relay_listener runs.
        let run2 = "00112233445566778899aabbccddeeff";
        let dead_root = env.candidate.state_root.join("run/graphs").join(run2);
        let (dead_err, _writes) = with_provider(
            &env.candidate,
            dead_root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                panic!(
                    "dead managed owner must refuse before engine inspect/unpause: {method} {path}"
                );
            },
            |_, _, _| panic!("dead managed owner must not execute guest work"),
            || {
                let (mut dead_runtime, dead_receipt, dead_dir) =
                    make_sleeping_relay_setup(&env, run2, &web_id);
                dead_runtime.managed.shutdown().unwrap();
                let err = dead_runtime.cleanup(&env.candidate, false).unwrap_err();
                let untouched: Receipt = state::read(&dead_dir.join("state.json")).unwrap();
                assert_eq!(untouched.phase, dead_receipt.phase);
                err
            },
        );
        assert_ne!(dead_err.code, "");
    }

    fn make_dead_owner_identity() -> crate::provider::identity::ProcessIdentity {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("0.05")
            .spawn()
            .unwrap();
        let identity = crate::provider::identity::observe(child.id() as i32).unwrap();
        child.wait().unwrap();
        identity
    }

    fn attach_host_dependency_service(receipt: &mut Receipt) {
        let startup = receipt.relay_startup.as_mut().unwrap();
        startup.control_only = false;
        startup.guest_root = None;
        startup.services.insert(
            "web".into(),
            serde_json::from_value(json!({
                "generation": "6".repeat(32),
                "phase": "released",
                "started_at": "2026-01-01T00:00:00Z",
                "bindings": {
                    "host-api": {
                        "slot": 0,
                        "port": 8080,
                        "aliases": [],
                        "process": {
                            "pid": 4242,
                            "start": 999,
                            "address": "127.0.0.1",
                            "port": 8080
                        }
                    }
                }
            }))
            .unwrap(),
        );
        assert!(
            receipt.relay_startup.as_ref().unwrap().valid(receipt),
            "host-dependency relay_startup fixture must validate"
        );
    }

    fn kill_foreground_and_relay_owner(
        candidate: &Candidate,
        run: &str,
        _control_root: &Path,
        runtime: HostRelayRuntime,
    ) -> crate::owned_tmp_root::OwnedTmpRoot {
        let fg_root = crate::owned_tmp_root::OwnedTmpRoot::new(
            crate::provider::graph::foreground::transport::root(candidate, run).unwrap(),
        );
        let published =
            crate::provider::graph::foreground::transport::Publication::bind(candidate, run)
                .unwrap();
        drop(published);
        let dead = make_dead_owner_identity();
        let fg_owner_path = fg_root.join("owner.json");
        let mut fg_record: Value = state::read(&fg_owner_path).unwrap();
        fg_record["process"] = serde_json::to_value(&dead).unwrap();
        state::write(&fg_owner_path, &fg_record).unwrap();

        // Dropping HostRelayRuntime cleanly retires the managed relay control
        // publication while preserving the scoped control_root/relay-control
        // lock directory, matching an exited relay owner observed as Absent.
        drop(runtime);
        fg_root
    }

    #[test]
    fn ambiguous_pause_cleanup_crash_before_enrollment_recovers_while_peer_stays_up() {
        let env = TestEnv::new("hack-relay-ambig-crash");
        let run = "1234567890abcdef1234567890abcdef";
        let peer_run = "fedcba0987654321fedcba0987654321";
        let web_id = "1".repeat(64);
        let peer_id = "2".repeat(64);
        let root = env.candidate.state_root.join("run/graphs").join(run);
        let peer_root = env.candidate.state_root.join("run/graphs").join(peer_run);

        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        // Start with paused=false while web_id is in sleep_pending to trigger the
        // ambiguous in-flight pause branch in thaw_for_cleanup.
        let paused = Arc::new(AtomicBool::new(false));
        let present = Arc::new(AtomicBool::new(true));
        let running = Arc::new(AtomicBool::new(true));
        let peer_touched = Arc::new(AtomicBool::new(false));
        let agent = spawn_mock_agent_server(
            env.agent_sock.clone(),
            Arc::clone(&events),
            Arc::clone(&paused),
            root.join("state.json"),
            1,
        );

        let events_req = Arc::clone(&events);
        let paused_req = Arc::clone(&paused);
        let present_req = Arc::clone(&present);
        let running_req = Arc::clone(&running);
        let peer_touched_req = Arc::clone(&peer_touched);
        let web_id_req = web_id.clone();
        let peer_id_req = peer_id.clone();
        let web_name_req = format!("hkg-{run}-container-0");
        let root_req = root.clone();

        let (recovered, _writes) = with_provider(
            &env.candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if path.contains(&peer_id_req) || path.contains(peer_run) {
                    peer_touched_req.store(true, Ordering::SeqCst);
                    panic!("peer container/run must never be mutated: {method} {path}");
                }
                if method == Method::GET
                    && (path == format!("/v1.53/containers/{web_id_req}/json")
                        || path == format!("/v1.53/containers/{web_name_req}/json"))
                {
                    if !present_req.load(Ordering::SeqCst) {
                        return Err(CandidateError::new("engine_not_found", "removed"));
                    }
                    let receipt_req: Receipt = state::read(&root_req.join("state.json")).unwrap();
                    return Ok(container_json(
                        &receipt_req,
                        running_req.load(Ordering::SeqCst),
                        paused_req.load(Ordering::SeqCst),
                    ));
                }
                if method == Method::POST
                    && path == format!("/v1.53/containers/{web_id_req}/unpause")
                {
                    events_req.lock().unwrap().push("unpause".into());
                    paused_req.store(false, Ordering::SeqCst);
                    return Ok(Value::Null);
                }
                if method == Method::POST
                    && path.starts_with(&format!("/v1.53/containers/{web_id_req}/stop"))
                {
                    assert!(
                        !paused_req.load(Ordering::SeqCst),
                        "stop must not run while container is paused"
                    );
                    events_req.lock().unwrap().push("stop".into());
                    running_req.store(false, Ordering::SeqCst);
                    return Ok(Value::Null);
                }
                if method == Method::DELETE
                    && path == format!("/v1.53/containers/{web_id_req}?v=true")
                {
                    events_req.lock().unwrap().push("delete".into());
                    present_req.store(false, Ordering::SeqCst);
                    return Ok(Value::Null);
                }
                panic!("unexpected request {method} {path}");
            },
            |script, _, _| {
                if script.contains("startup-absent-v1") {
                    "startup-absent-v1\n".into()
                } else if script.contains("startup-cleanup-v1") {
                    "startup-cleanup-v1\n".into()
                } else {
                    super::super::super::STORAGE_BARRIER_DONE.into()
                }
            },
            || {
                // Set up a live peer run on the exact same shared VM.
                let (_peer_runtime, mut peer_receipt, _) =
                    make_sleeping_relay_setup(&env, peer_run, &peer_id);
                peer_receipt.phase = "ready-observed".into();
                state::write(&peer_root.join("state.json"), &peer_receipt).unwrap();
                let _peer_fg_guard = crate::owned_tmp_root::OwnedTmpRoot::new(
                    crate::provider::graph::foreground::transport::root(&env.candidate, peer_run)
                        .unwrap(),
                );
                let _peer_publication =
                    crate::provider::graph::foreground::transport::Publication::bind(
                        &env.candidate,
                        peer_run,
                    )
                    .unwrap();

                // Set up target run in sleep-intent with an ambiguous sleep_pending entry
                // and a host-dependency relay binding.
                let (mut runtime, mut receipt, _) = make_sleeping_relay_setup(&env, run, &web_id);
                let control_root = runtime.endpoint().runtime_root().to_path_buf();
                receipt.phase = "sleep-intent".into();
                receipt.sleep_pending.insert(web_id.clone());
                attach_host_dependency_service(&mut receipt);
                state::write(&root.join("state.json"), &receipt).unwrap();

                // Step 1: foreground owner begins cleanup on ambiguous sleep_pending and
                // crashes right after committing the lockout phase, BEFORE relay cleanup enrollment.
                let err = crate::provider::graph::sleep::with_sleep_fault(
                    "thaw-after-ambiguous-lockout",
                    || runtime.cleanup(&env.candidate, false),
                )
                .unwrap_err();
                assert_eq!(err.code, "graph_fault_injected");

                let after_crash: Receipt = state::read(&root.join("state.json")).unwrap();
                assert_eq!(after_crash.phase, "reconciled-cleanup-only");
                assert!(after_crash.relay_cleanup.is_none());
                assert!(after_crash.sleep_pending.contains(&web_id));

                // Sleep and wake must remain permanently locked out for this generation.
                assert!(crate::provider::graph::sleep(&env.candidate, run).is_err());
                assert!(crate::provider::graph::wake(&env.candidate, run).is_err());

                // Simulate the delayed in-flight pause settling while the owner dies,
                // while the peer stays up.
                paused.store(true, Ordering::SeqCst);
                let _fg_guard =
                    kill_foreground_and_relay_owner(&env.candidate, run, &control_root, runtime);

                let selection =
                    crate::provider::graph::foreground_owner(&env.candidate, run).unwrap();
                assert_eq!(selection["phase"], "reconciled-cleanup-only");
                assert_eq!(selection["foreground"], "exited");
                assert_eq!(selection["cross_boot_relay"], true);
                let expected_sha = selection["receipt_sha256"].as_str().unwrap().to_owned();

                // Step 3: same-boot dead-owner recovery cleanly thaws, stops orphan relay,
                // removes containers, clears sleep_pending, and retires the run while the peer stays up.
                crate::provider::graph::recover_live_owner(&env.candidate, run, &expected_sha)
                    .unwrap()
            },
        );

        agent.join().unwrap();
        assert_eq!(recovered["recovered"], true);
        assert_eq!(recovered["same_boot"], true);
        assert_eq!(recovered["publisher_retired"], true);
        assert_eq!(recovered["phase"], "stopped-data-retained");
        assert!(
            !peer_touched.load(Ordering::SeqCst),
            "peer container must remain completely untouched"
        );
        let peer_after: Receipt = state::read(&peer_root.join("state.json")).unwrap();
        assert_eq!(peer_after.phase, "ready-observed");
        let final_receipt: Receipt = state::read(&root.join("state.json")).unwrap();
        assert_eq!(final_receipt.phase, "stopped-data-retained");
        assert!(final_receipt.sleep_pending.is_empty());
        assert!(final_receipt.wake_pending.is_empty());
        let recorded = events.lock().unwrap();
        let unpause_idx = recorded.iter().position(|e| e == "unpause").unwrap();
        let relay_idx = recorded
            .iter()
            .position(|e| e == "stop_relay_listener")
            .unwrap();
        let delete_idx = recorded.iter().position(|e| e == "delete").unwrap();
        assert!(
            unpause_idx < relay_idx && relay_idx < delete_idx,
            "expected unpause -> stop_relay_listener -> delete, got {recorded:?}"
        );
    }

    #[test]
    fn same_boot_dead_owner_recovery_of_sleeping_run_with_host_dependency_thaws_before_orphan_relay_stop()
     {
        let env = TestEnv::new("hack-relay-sleep-dead");
        let run = "abcdef1234567890abcdef1234567890";
        let web_id = "3".repeat(64);
        let root = env.candidate.state_root.join("run/graphs").join(run);

        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let paused = Arc::new(AtomicBool::new(true));
        let present = Arc::new(AtomicBool::new(true));
        let running = Arc::new(AtomicBool::new(true));
        let agent = spawn_mock_agent_server(
            env.agent_sock.clone(),
            Arc::clone(&events),
            Arc::clone(&paused),
            root.join("state.json"),
            1,
        );

        let events_req = Arc::clone(&events);
        let paused_req = Arc::clone(&paused);
        let present_req = Arc::clone(&present);
        let running_req = Arc::clone(&running);
        let web_id_req = web_id.clone();
        let web_name_req = format!("hkg-{run}-container-0");
        let root_req = root.clone();

        let (recovered, _writes) = with_provider(
            &env.candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET
                    && (path == format!("/v1.53/containers/{web_id_req}/json")
                        || path == format!("/v1.53/containers/{web_name_req}/json"))
                {
                    if !present_req.load(Ordering::SeqCst) {
                        return Err(CandidateError::new("engine_not_found", "removed"));
                    }
                    let receipt_req: Receipt = state::read(&root_req.join("state.json")).unwrap();
                    return Ok(container_json(
                        &receipt_req,
                        running_req.load(Ordering::SeqCst),
                        paused_req.load(Ordering::SeqCst),
                    ));
                }
                if method == Method::POST
                    && path == format!("/v1.53/containers/{web_id_req}/unpause")
                {
                    events_req.lock().unwrap().push("unpause".into());
                    paused_req.store(false, Ordering::SeqCst);
                    return Ok(Value::Null);
                }
                if method == Method::POST
                    && path.starts_with(&format!("/v1.53/containers/{web_id_req}/stop"))
                {
                    assert!(
                        !paused_req.load(Ordering::SeqCst),
                        "stop must not run while container is paused"
                    );
                    events_req.lock().unwrap().push("stop".into());
                    running_req.store(false, Ordering::SeqCst);
                    return Ok(Value::Null);
                }
                if method == Method::DELETE
                    && path == format!("/v1.53/containers/{web_id_req}?v=true")
                {
                    events_req.lock().unwrap().push("delete".into());
                    present_req.store(false, Ordering::SeqCst);
                    return Ok(Value::Null);
                }
                panic!("unexpected request {method} {path}");
            },
            |script, _, _| {
                if script.contains("startup-absent-v1") {
                    "startup-absent-v1\n".into()
                } else if script.contains("startup-cleanup-v1") {
                    "startup-cleanup-v1\n".into()
                } else {
                    super::super::super::STORAGE_BARRIER_DONE.into()
                }
            },
            || {
                let (runtime, mut receipt, _) = make_sleeping_relay_setup(&env, run, &web_id);
                let control_root = runtime.endpoint().runtime_root().to_path_buf();
                receipt.phase = "sleeping".into();
                attach_host_dependency_service(&mut receipt);
                state::write(&root.join("state.json"), &receipt).unwrap();
                let _fg_guard =
                    kill_foreground_and_relay_owner(&env.candidate, run, &control_root, runtime);

                let selection =
                    crate::provider::graph::foreground_owner(&env.candidate, run).unwrap();
                assert_eq!(selection["phase"], "sleeping");
                assert_eq!(selection["foreground"], "exited");
                assert_eq!(selection["cross_boot_relay"], true);
                let expected_sha = selection["receipt_sha256"].as_str().unwrap().to_owned();

                crate::provider::graph::recover_live_owner(&env.candidate, run, &expected_sha)
                    .unwrap()
            },
        );

        agent.join().unwrap();
        assert_eq!(recovered["recovered"], true);
        assert_eq!(recovered["same_boot"], true);
        assert_eq!(recovered["publisher_retired"], true);
        assert_eq!(recovered["phase"], "stopped-data-retained");
        let recorded = events.lock().unwrap();
        assert_eq!(
            *recorded,
            vec!["unpause", "stop_relay_listener", "stop", "delete"]
        );
    }

    #[test]
    fn reconciled_cleanup_only_interrupted_after_clearing_last_pending_pause_still_thaws_and_recovers_with_peer_running()
     {
        let env = TestEnv::new("hack-relay-reconciled-clear-pending");
        let run = "567890abcdef1234567890abcdef1234";
        let peer_run = "fedcba0987654321fedcba0987654321";
        let web_id = "4".repeat(64);
        let peer_id = "5".repeat(64);
        let root = env.candidate.state_root.join("run/graphs").join(run);
        let peer_root = env.candidate.state_root.join("run/graphs").join(peer_run);

        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        // The delayed pause has already landed before retry begins.
        let paused = Arc::new(AtomicBool::new(true));
        let present = Arc::new(AtomicBool::new(true));
        let running = Arc::new(AtomicBool::new(true));
        let peer_touched = Arc::new(AtomicBool::new(false));
        let agent = spawn_mock_agent_server(
            env.agent_sock.clone(),
            Arc::clone(&events),
            Arc::clone(&paused),
            root.join("state.json"),
            1,
        );

        let events_req = Arc::clone(&events);
        let paused_req = Arc::clone(&paused);
        let present_req = Arc::clone(&present);
        let running_req = Arc::clone(&running);
        let peer_touched_req = Arc::clone(&peer_touched);
        let web_id_req = web_id.clone();
        let peer_id_req = peer_id.clone();
        let web_name_req = format!("hkg-{run}-container-0");
        let root_req = root.clone();

        let (recovered, _writes) = with_provider(
            &env.candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if path.contains(&peer_id_req) || path.contains(peer_run) {
                    peer_touched_req.store(true, Ordering::SeqCst);
                    panic!("peer container/run must never be mutated: {method} {path}");
                }
                if method == Method::GET
                    && (path == format!("/v1.53/containers/{web_id_req}/json")
                        || path == format!("/v1.53/containers/{web_name_req}/json"))
                {
                    if !present_req.load(Ordering::SeqCst) {
                        return Err(CandidateError::new("engine_not_found", "removed"));
                    }
                    let receipt_req: Receipt = state::read(&root_req.join("state.json")).unwrap();
                    return Ok(container_json(
                        &receipt_req,
                        running_req.load(Ordering::SeqCst),
                        paused_req.load(Ordering::SeqCst),
                    ));
                }
                if method == Method::POST
                    && path == format!("/v1.53/containers/{web_id_req}/unpause")
                {
                    events_req.lock().unwrap().push("unpause".into());
                    paused_req.store(false, Ordering::SeqCst);
                    return Ok(Value::Null);
                }
                if method == Method::POST
                    && path.starts_with(&format!("/v1.53/containers/{web_id_req}/stop"))
                {
                    assert!(
                        !paused_req.load(Ordering::SeqCst),
                        "stop must not run while container is paused"
                    );
                    events_req.lock().unwrap().push("stop".into());
                    running_req.store(false, Ordering::SeqCst);
                    return Ok(Value::Null);
                }
                if method == Method::DELETE
                    && path == format!("/v1.53/containers/{web_id_req}?v=true")
                {
                    events_req.lock().unwrap().push("delete".into());
                    present_req.store(false, Ordering::SeqCst);
                    return Ok(Value::Null);
                }
                panic!("unexpected request {method} {path}");
            },
            |script, _, _| {
                if script.contains("startup-absent-v1") {
                    "startup-absent-v1\n".into()
                } else if script.contains("startup-cleanup-v1") {
                    "startup-cleanup-v1\n".into()
                } else {
                    super::super::super::STORAGE_BARRIER_DONE.into()
                }
            },
            || {
                // Keep a live peer run active on the exact same shared VM.
                let (_peer_runtime, mut peer_receipt, _) =
                    make_sleeping_relay_setup(&env, peer_run, &peer_id);
                peer_receipt.phase = "ready-observed".into();
                state::write(&peer_root.join("state.json"), &peer_receipt).unwrap();
                let _peer_fg_guard = crate::owned_tmp_root::OwnedTmpRoot::new(
                    crate::provider::graph::foreground::transport::root(&env.candidate, peer_run)
                        .unwrap(),
                );
                let _peer_publication =
                    crate::provider::graph::foreground::transport::Publication::bind(
                        &env.candidate,
                        peer_run,
                    )
                    .unwrap();

                // Start from reconciled-cleanup-only with one pending pause whose
                // container now reports Paused == true, and an exited owner.
                let (runtime, mut receipt, _) = make_sleeping_relay_setup(&env, run, &web_id);
                let control_root = runtime.endpoint().runtime_root().to_path_buf();
                receipt.phase = "reconciled-cleanup-only".into();
                receipt.sleep_pending.insert(web_id.clone());
                attach_host_dependency_service(&mut receipt);
                state::write(&root.join("state.json"), &receipt).unwrap();
                let _fg_guard =
                    kill_foreground_and_relay_owner(&env.candidate, run, &control_root, runtime);

                let selection =
                    crate::provider::graph::foreground_owner(&env.candidate, run).unwrap();
                assert_eq!(selection["phase"], "reconciled-cleanup-only");
                let expected_sha = selection["receipt_sha256"].as_str().unwrap().to_owned();

                // Step 1: interrupt recovery IMMEDIATELY after the last sleep_pending
                // entry is cleared and written to disk, before collect/unpause runs.
                let err = crate::provider::graph::sleep::with_sleep_fault(
                    "thaw-after-clearing-pending",
                    || {
                        crate::provider::graph::recover_live_owner(
                            &env.candidate,
                            run,
                            &expected_sha,
                        )
                    },
                )
                .unwrap_err();
                assert_eq!(err.code, "graph_fault_injected");

                // Durable state now has reconciled-cleanup-only with empty pending sets,
                // while the container is still paused on the engine.
                let after_clear: Receipt = state::read(&root.join("state.json")).unwrap();
                assert_eq!(after_clear.phase, "reconciled-cleanup-only");
                assert!(after_clear.sleep_pending.is_empty());
                assert!(after_clear.wake_pending.is_empty());
                assert!(paused.load(Ordering::SeqCst));
                assert!(events.lock().unwrap().is_empty());

                // Step 2: the next recovery/down attempt MUST resume the saved
                // live-owner recovery selection, still inspect and thaw the paused
                // container, retire the orphan relay, and finish cleanly while the
                // peer stays running.
                let retry_selection =
                    crate::provider::graph::foreground_owner(&env.candidate, run).unwrap();
                assert_eq!(retry_selection["live_owner_recovery"], expected_sha);
                let retry_sha = retry_selection["live_owner_recovery"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                crate::provider::graph::recover_live_owner(&env.candidate, run, &retry_sha).unwrap()
            },
        );

        agent.join().unwrap();
        assert_eq!(recovered["recovered"], true);
        assert_eq!(recovered["same_boot"], true);
        assert_eq!(recovered["publisher_retired"], true);
        assert_eq!(recovered["phase"], "stopped-data-retained");
        assert!(
            !peer_touched.load(Ordering::SeqCst),
            "peer container must remain completely untouched"
        );
        let peer_after: Receipt = state::read(&peer_root.join("state.json")).unwrap();
        assert_eq!(peer_after.phase, "ready-observed");
        let final_receipt: Receipt = state::read(&root.join("state.json")).unwrap();
        assert_eq!(final_receipt.phase, "stopped-data-retained");
        assert!(final_receipt.sleep_pending.is_empty());
        assert!(final_receipt.wake_pending.is_empty());
        let recorded = events.lock().unwrap();
        assert_eq!(
            *recorded,
            vec!["unpause", "stop_relay_listener", "stop", "delete"]
        );
    }

    #[test]
    fn dependency_refresh_noop_checks_every_precondition() {
        let env = TestEnv::new("hack-relay-noop");
        let run = "f".repeat(32);
        let web_id = "2".repeat(64);
        let root = env.candidate.state_root.join("run/graphs").join(&run);

        let _ = with_provider(
            &env.candidate,
            root.join("state.json"),
            |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                panic!("unexpected request {method} {path}");
            },
            |_, _, _| panic!("dependency_refresh_noop must not execute guest work"),
            || {
                let (mut runtime, mut receipt, root) =
                    make_sleeping_relay_setup(&env, &run, &web_id);
                receipt.phase = "ready-observed".into();
                receipt.relay_startup.as_mut().unwrap().services.clear();
                assert!(runtime.dependency_refresh_noop(&receipt, &root));

                // 1. Active one-off job targets
                runtime.job_targets.insert("job".into(), Vec::new());
                assert!(!runtime.dependency_refresh_noop(&receipt, &root));
                runtime.job_targets.clear();
                assert!(runtime.dependency_refresh_noop(&receipt, &root));

                // 2. Admitted host dependencies
                let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let endpoint = HostEndpoint::capture(
                    std::process::id() as i32,
                    listener.local_addr().unwrap().port(),
                )
                .unwrap();
                runtime.dependencies.insert(
                    ("web".into(), "host-db".into()),
                    Dependency {
                        service: "web".into(),
                        binding: "host-db".into(),
                        slot: 0,
                        port: 5432,
                        aliases: Vec::new(),
                        endpoint,
                        refresh: None,
                    },
                );
                assert!(!runtime.dependency_refresh_noop(&receipt, &root));
                runtime.dependencies.clear();
                drop(listener);
                assert!(runtime.dependency_refresh_noop(&receipt, &root));

                // 3. Non-ready phase
                receipt.phase = "sleeping".into();
                assert!(!runtime.dependency_refresh_noop(&receipt, &root));
                receipt.phase = "ready-observed".into();
                assert!(runtime.dependency_refresh_noop(&receipt, &root));

                // 4. Extending in progress
                receipt.extending.insert("api".into());
                assert!(!runtime.dependency_refresh_noop(&receipt, &root));
                receipt.extending.clear();
                assert!(runtime.dependency_refresh_noop(&receipt, &root));

                // 5. Admitted relay startup service bindings
                attach_host_dependency_service(&mut receipt);
                assert!(!runtime.dependency_refresh_noop(&receipt, &root));
                receipt.relay_startup.as_mut().unwrap().services.clear();
                assert!(runtime.dependency_refresh_noop(&receipt, &root));

                // 6. Pending one-off.json record
                let one_off = root.join("one-off.json");
                fs::write(&one_off, b"{}").unwrap();
                assert!(!runtime.dependency_refresh_noop(&receipt, &root));
                fs::remove_file(&one_off).unwrap();
                assert!(runtime.dependency_refresh_noop(&receipt, &root));

                // 7. Incomplete dependency-rebind.json journal
                let rebind_journal = root.join("dependency-rebind.json");
                fs::write(&rebind_journal, b"{\"phase\":\"intent\"}").unwrap();
                assert!(!runtime.dependency_refresh_noop(&receipt, &root));
                fs::remove_file(&rebind_journal).unwrap();
                assert!(runtime.dependency_refresh_noop(&receipt, &root));

                // 8. Pending dependency-rebind.pending journal
                let rebind_pending = root.join("dependency-rebind.pending");
                fs::write(&rebind_pending, b"{}").unwrap();
                assert!(!runtime.dependency_refresh_noop(&receipt, &root));
                fs::remove_file(&rebind_pending).unwrap();
                assert!(runtime.dependency_refresh_noop(&receipt, &root));
            },
        );
    }
}
