//! Durable graph bridge ownership, with explicit relay intent and cleanup phases.
use super::*;
use std::os::unix::fs::DirBuilderExt;

#[cfg(any(test, target_os = "macos"))]
mod restart_rebind;
#[cfg(all(test, target_os = "macos"))]
pub(super) use restart_rebind::probe_tick;
#[cfg(target_os = "macos")]
pub(super) use restart_rebind::{
    Rebind, changed_publications, reserve_rebind, retire_rebind, supervise_probes,
    supervised_service,
};

#[cfg(target_os = "macos")]
pub(super) mod cleanup;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    pub reservation: String,
    pub run: String,
    pub service: String,
    pub generation: String,
    pub container_id: String,
    pub network_id: String,
    pub boot_id: String,
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<relay::Relay>,
    /// Set for a loopback TCP publication bridge: the reviewed host port and the
    /// container target it forwards to. Absent for route and legacy bridges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loopback_port: Option<LoopbackPort>,
}
#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Store {
    version: u32,
    owner: String,
    #[serde(default)]
    next_launch_serial: u64,
    slots: BTreeMap<u8, Assignment>,
}
fn root(candidate: &Candidate) -> PathBuf {
    candidate.state_root.join("run/bridge-assignments")
}
fn invalid() -> CandidateError {
    error(
        "bridge_assignment",
        "Invalid or foreign bridge assignment receipt.",
    )
}
fn validate(store: &Store, owner: &str, capacity: u8) -> Result<(), CandidateError> {
    if store.version != 1
        || store.owner != owner
        || store.slots.len() > capacity as usize
        || store.next_launch_serial > i64::MAX as u64
    {
        return Err(invalid());
    }
    let mut services = std::collections::BTreeSet::new();
    let mut reservations = std::collections::BTreeSet::new();
    let mut serials = std::collections::BTreeSet::new();
    for (slot, a) in &store.slots {
        if *slot >= capacity
            || !hex(&a.reservation, 32)
            || !reservations.insert(&a.reservation)
            || !hex(&a.run, 32)
            || a.service.is_empty()
            || a.service.len() > 128
            || !services.insert((&a.run, &a.service, a.loopback_port.map(|p| p.host_port)))
            || a.loopback_port
                .is_some_and(|p| p.host_port == 0 || p.target == 0)
            || !hex(&a.generation, 64)
            || !hex(&a.container_id, 64)
            || !hex(&a.network_id, 64)
            || a.boot_id.len() != 36
            || !a
                .boot_id
                .bytes()
                .all(|c| c.is_ascii_hexdigit() || c == b'-')
            || !["reserved", "starting", "running", "stopping", "stopped"]
                .contains(&a.phase.as_str())
            || (a.phase == "reserved") != a.relay.is_none()
            || a.relay.as_ref().is_some_and(|r| {
                !r.valid()
                    || r.launch_serial > store.next_launch_serial
                    || (r.launch_serial != 0 && !serials.insert(r.launch_serial))
            })
        {
            return Err(invalid());
        }
    }
    Ok(())
}
/// Called only while holding the provider mutation lock, immediately after
/// creating a previously absent owner. Existing owners must use verification.
/// Legacy enabled pools without a registry require explicit recovery; a missing
/// file is never promoted into evidence that no reservations previously existed.
pub(in crate::provider) fn initialize_owner_registry(
    candidate: &Candidate,
    owner: &state::Owner,
) -> Result<(), CandidateError> {
    if let Some(intent) = owner.application_bridge {
        initialize_registry(candidate, &owner.token, intent.slots)?;
    }
    Ok(())
}

fn initialize_registry(
    candidate: &Candidate,
    owner: &str,
    capacity: u8,
) -> Result<(), CandidateError> {
    if !hex(owner, 32) || capacity == 0 || capacity > 32 {
        return Err(invalid());
    }
    let directory = root(candidate);
    let store = Store {
        version: 1,
        owner: owner.into(),
        next_launch_serial: 0,
        slots: BTreeMap::new(),
    };
    validate(&store, owner, capacity)?;
    state::private_directory(directory.parent().ok_or_else(invalid)?)?;
    // create_dir, unlike create_dir_all, refuses all prior directories and aliases.
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .map_err(state::io)?;
    state::write(&directory.join("state.json"), &store)
}

/// The guest boot ids this run's slots record, from the pool's validated registry
/// (none without a bridge intent). Selection evidence only: dead-owner recovery still
/// matches each against the run's own receipt evidence (`boot_match::receipt_boot`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(in crate::provider) fn run_boots(
    candidate: &Candidate,
    owner: &state::Owner,
    run: &str,
) -> Result<Vec<String>, CandidateError> {
    let Some(intent) = owner.application_bridge else {
        return Ok(Vec::new());
    };
    let store = read_owner_registry(candidate, &owner.token, intent.slots, false)?;
    let mut boots: Vec<String> = Vec::new();
    for assignment in store.slots.values().filter(|a| a.run == run) {
        if !boots.contains(&assignment.boot_id) {
            boots.push(assignment.boot_id.clone());
        }
    }
    Ok(boots)
}

pub(in crate::provider) fn verify_owner_registry(
    candidate: &Candidate,
    owner: &state::Owner,
) -> Result<(), CandidateError> {
    if let Some(intent) = owner.application_bridge {
        read_owner_registry(candidate, &owner.token, intent.slots, false)?;
    }
    Ok(())
}

/// Active routes and published ports by selected service. An append can reuse only
/// the assignments for those services on its own run, never a sibling's slots.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeDemand {
    run: Option<String>,
    services: BTreeMap<String, u8>,
}

impl BridgeDemand {
    pub(in crate::provider) fn total(&self) -> Result<super::super::BridgeIntent, CandidateError> {
        let invalid = || error("invalid_arguments", "Invalid project bridge demand.");
        if self.run.as_ref().is_some_and(|run| !hex(run, 32))
            || self
                .services
                .iter()
                .any(|(name, n)| name.is_empty() || name.len() > 128 || *n == 0)
        {
            return Err(invalid());
        }
        let total = self
            .services
            .values()
            .try_fold(0u8, |sum, n| sum.checked_add(*n))
            .ok_or_else(invalid)?;
        super::super::BridgeIntent::new(total)
    }

    pub(in crate::provider) fn check(
        &self,
        candidate: &Candidate,
        owner: &state::Owner,
        total: super::super::BridgeIntent,
    ) -> Result<(), CandidateError> {
        super::super::bridge::Request::Minimum(total).check(owner.application_bridge)?;
        let capacity = owner.application_bridge.map_or(0, |bridge| bridge.slots);
        let store = read_owner_registry(candidate, &owner.token, capacity, false)?;
        let needed = self.additional_slots(&store);
        require_available(capacity, store.slots.len(), needed)
    }

    fn additional_slots(&self, store: &Store) -> usize {
        let mut needs = self.services.clone();
        for held in store
            .slots
            .values()
            .filter(|held| Some(&held.run) == self.run.as_ref())
        {
            if let Some(remaining) = needs.get_mut(&held.service) {
                *remaining = remaining.saturating_sub(1);
            }
        }
        needs.values().map(|n| usize::from(*n)).sum()
    }
}

/// Refuse a start that needs `required` application bridge sockets when other runs
/// already hold more of the running pool's slots than that leaves free (U13). `own_run`
/// is the run this start restores, whose own slots stay available to it.
///
/// Early and advisory: it reads the validated registry and reserves nothing. Slot
/// reservation at graph start, under the provider mutation lock, stays the authority,
/// so a run that takes slots after this check still meets `bridge_capacity_exhausted`
/// there. A pool without bridges, or a start needing none, passes.
pub(in crate::provider) fn require_free_slots(
    candidate: &Candidate,
    owner: &state::Owner,
    required: u8,
    own_run: Option<&str>,
) -> Result<(), CandidateError> {
    let Some(intent) = owner.application_bridge else {
        return Ok(());
    };
    let store = read_owner_registry(candidate, &owner.token, intent.slots, false)?;
    check_free_slots(&store, intent.slots, required, own_run)
}

fn check_free_slots(
    store: &Store,
    capacity: u8,
    required: u8,
    own_run: Option<&str>,
) -> Result<(), CandidateError> {
    let held = store
        .slots
        .values()
        .filter(|a| Some(a.run.as_str()) != own_run)
        .count();
    require_available(capacity, held, usize::from(required))
}

fn require_available(capacity: u8, held: usize, required: usize) -> Result<(), CandidateError> {
    if required <= usize::from(capacity).saturating_sub(held) {
        return Ok(());
    }
    Err(error(
        "bridge_capacity_exhausted",
        "The running native pool has too few free application bridge sockets for the selected routes and published ports. Stop a project using those sockets or select fewer services, then retry.",
    ))
}

fn read_owner_registry(
    candidate: &Candidate,
    owner: &str,
    capacity: u8,
    allow_pending: bool,
) -> Result<Store, CandidateError> {
    let directory = root(candidate);
    state::check_private_directory(&directory)?;
    if !allow_pending {
        match fs::symlink_metadata(directory.join("state.pending")) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(invalid()),
        }
    }
    let store: Store = state::read_bounded(&directory.join("state.json"), 65536)?;
    validate(&store, owner, capacity)?;
    Ok(store)
}

impl Resource {
    /// Join a committed Unix publication to its current bridge and ready
    /// container. No engine request, lease acquisition or publication here.
    pub(in crate::provider) fn published_route(
        candidate: &Candidate,
        owner: &state::Owner,
        slot: u8,
        run: &str,
        reservation: &str,
        hosts: &[String],
    ) -> Option<Self> {
        let store = read_owner_registry(
            candidate,
            &owner.token,
            owner.application_bridge?.slots,
            false,
        )
        .ok()?;
        let assignment = store.slots.get(&slot)?;
        if assignment.run != run || assignment.reservation != reservation {
            return None;
        }
        assignment.published_route(
            candidate,
            &owner.token,
            owner.guest_boot_id.as_deref()?,
            hosts,
        )
    }
}

impl Assignment {
    pub(super) fn published_route(
        &self,
        candidate: &Candidate,
        owner: &str,
        boot: &str,
        hosts: &[String],
    ) -> Option<Resource> {
        if self.phase != "running" || self.loopback_port.is_some() || self.boot_id != boot {
            return None;
        }
        let relay = self.relay.as_ref()?;
        let resource = self.ready_resource(candidate, owner)?;
        let route = resource.routing.as_ref()?;
        (resource.kind == Kind::Container
            && resource.key == self.service
            && resource.id.as_ref() == Some(&self.container_id)
            && resource.phase == "started"
            && relay.transport == relay::Transport::ReservationV1
            && route.port == relay.port
            && route.hostnames == hosts)
            .then_some(resource)
    }

    fn ready_resource(&self, candidate: &Candidate, owner: &str) -> Option<Resource> {
        // As in native_targets, even a damaged Compose journal takes
        // precedence over a native journal with the same run id.
        #[cfg(feature = "native-config-plan")]
        if !compose_journal_exists(candidate, &self.run) {
            return native::published_resource(
                candidate,
                owner,
                &self.boot_id,
                &self.run,
                &self.service,
            );
        }
        let root = directory(candidate, &self.run).ok()?;
        let (mut receipt, root) = load_at(root, &self.run, owner).ok()?;
        if receipt.phase != "ready-observed" || has_pending_journal(&root).ok()? {
            return None;
        }
        receipt
            .resources
            .remove(&format!("container:{}", self.service))
    }
}

/// The endpoint a bridge forwards to: the route/probe endpoint, or for a
/// loopback publication the container's endpoint at that publication's target.
fn bridge_endpoint<'s>(snapshot: &'s Snapshot, a: &Assignment) -> Option<&'s GuestEndpoint> {
    match a.loopback_port {
        None => snapshot.guest_endpoints.get(&a.service),
        Some(port) => snapshot
            .port_endpoints
            .get(&port_endpoint_key(&a.service, port.target)),
    }
}
/// What the bridge code needs from one native-format run: its resources (the
/// routed one carries the reviewed [`RoutingPlan`](crate::project::RoutingPlan)),
/// the route endpoint of each selected routed service that is currently
/// ready, and that service's container process.
pub(super) struct NativeTargets {
    pub(super) resources: BTreeMap<String, Resource>,
    pub(super) endpoints: BTreeMap<String, GuestEndpoint>,
    pub(super) pids: BTreeMap<String, u32>,
}

/// The fence of a native-format run, or `None` when `run` is a Compose-format
/// run. A build without the native adapter has no native-format runs.
fn native_targets(
    candidate: &Candidate,
    engine: &impl Inspection,
    run: &str,
    services: &BTreeSet<&str>,
) -> Result<Option<NativeTargets>, CandidateError> {
    #[cfg(feature = "native-config-plan")]
    {
        // The two journals live in separate directories and nothing makes a run
        // id unique across them. A run with a Compose journal is always read as
        // Compose-format, exactly as before; a retained native journal under
        // the same id never redirects it. New runs cannot collide: each
        // journal's reservation refuses an id the other already holds.
        if compose_journal_exists(candidate, run) {
            return Ok(None);
        }
        native::routes::route_targets(candidate, engine, run, services)
    }
    #[cfg(not(feature = "native-config-plan"))]
    {
        let _ = (candidate, engine, run, services);
        Ok(None)
    }
}

/// The bridge fence: the current identity of selected publication targets.
///
/// Endpoints are admitted exactly as [`inspect_using`] admits them (a committed
/// ready graph; route endpoints only while the target's probe is healthy, port
/// endpoints while it is healthy or has no healthcheck) and carry the same
/// generation (owned container id and labels, every declared network attachment,
/// endpoint id, address, start time, guest boot). They are read from one GET per
/// graph network and, per target container, its GET plus, when probed, its probe
/// exec and sample: never the rest of the graph. A target that is absent,
/// stopped, restarting, detached or unhealthy has no endpoint, so every
/// assignment on it reads as stale.
pub(super) struct Targets {
    /// The Compose-format receipt; absent for a native-format run, whose
    /// resources are in `native`.
    receipt: Option<Receipt>,
    /// Resources of a native-format run (see [`native_targets`]).
    native: BTreeMap<String, Resource>,
    /// Route endpoints, keyed by service, at the service's probe port.
    endpoints: BTreeMap<String, GuestEndpoint>,
    /// Loopback endpoints, keyed by [`port_endpoint_key`].
    port_endpoints: BTreeMap<String, GuestEndpoint>,
    /// Container main process, keyed by service.
    pids: BTreeMap<String, u32>,
    pending_ports: bool,
}

impl Targets {
    fn endpoint(&self, a: &Assignment) -> Option<&GuestEndpoint> {
        match a.loopback_port {
            None => self.endpoints.get(&a.service),
            Some(port) => self
                .port_endpoints
                .get(&port_endpoint_key(&a.service, port.target)),
        }
    }
    /// The run's container resource for a service, whichever journal owns it.
    fn resource(&self, service: &str) -> Option<&Resource> {
        let key = format!("container:{service}");
        self.receipt
            .as_ref()
            .map_or(&self.native, |receipt| &receipt.resources)
            .get(&key)
            .filter(|resource| resource.kind == Kind::Container && resource.key == service)
    }
    fn current(&self, a: &Assignment, boot: &str) -> bool {
        self.endpoint(a)
            .is_some_and(|e| matches_endpoint(a, e, boot))
    }
}

#[cfg(test)]
fn inspect_targets(
    candidate: &Candidate,
    engine: &impl Inspection,
    run: &str,
    services: &std::collections::BTreeSet<&str>,
) -> Result<Targets, CandidateError> {
    inspect_targets_scoped(candidate, engine, run, services, None)
}

struct TargetRecordContext<'a> {
    receipt: &'a Receipt,
    networks: &'a BTreeMap<String, Option<Value>>,
    boot: &'a str,
    ready_scoped: bool,
}

#[derive(Default)]
struct TargetAccumulator {
    endpoints: BTreeMap<String, GuestEndpoint>,
    port_endpoints: BTreeMap<String, GuestEndpoint>,
    pids: BTreeMap<String, u32>,
    pending_ports: bool,
}

impl TargetAccumulator {
    fn record_service(
        &mut self,
        ctx: &TargetRecordContext<'_>,
        resource: &Resource,
        value: &Value,
        observation: Observation,
    ) -> Result<(), CandidateError> {
        let service = resource.key.as_str();
        self.pending_ports |= ctx.ready_scoped
            && !resource.loopback_ports.is_empty()
            && observation
                == (Observation::Running {
                    health: Health::Starting,
                });
        if ctx.ready_scoped
            && !ctx
                .receipt
                .readiness
                .get(service)
                .is_some_and(|goal| observation.satisfies(*goal))
        {
            return Ok(());
        }
        if !matches!(observation, Observation::Running { .. })
            || endpoint_network(ctx.receipt, value, ctx.networks)?.is_none()
        {
            return Ok(());
        }
        let scope = endpoints::EndpointScope {
            receipt: ctx.receipt,
            boot: ctx.boot,
            service,
        };
        if observation
            == (Observation::Running {
                health: Health::Healthy,
            })
            && let Some(probe) = ctx.receipt.probes.get(service)
        {
            self.endpoints.insert(
                service.to_owned(),
                endpoints::resolve_attached(value, ctx.networks, probe.config.port, &scope)?,
            );
        }
        if matches!(
            observation,
            Observation::Running {
                health: Health::Healthy | Health::None
            }
        ) {
            for port in &resource.loopback_ports {
                self.port_endpoints.insert(
                    port_endpoint_key(service, port.target),
                    endpoints::resolve_attached(value, ctx.networks, port.target, &scope)?,
                );
            }
        }
        if let Some(pid) = value["State"]["Pid"]
            .as_u64()
            .filter(|p| (2..=i32::MAX as u64).contains(p))
        {
            self.pids.insert(service.to_owned(), pid as u32);
        }
        Ok(())
    }

    fn apply_to(self, targets: &mut Targets) {
        targets.endpoints = self.endpoints;
        targets.port_endpoints = self.port_endpoints;
        targets.pids = self.pids;
        targets.pending_ports = self.pending_ports;
    }
}

fn load_admitted_targets(
    candidate: &Candidate,
    engine: &impl Inspection,
    run: &str,
    services: &BTreeSet<&str>,
    ready_service: Option<(&str, &str)>,
) -> Result<(Targets, bool), CandidateError> {
    // A native-format run keeps its own journal. Its fence admits only the
    // routed service of a ready run; it has no per-service startup admission.
    if let Some(native) = native_targets(candidate, engine, run, services)? {
        if ready_service.is_some() {
            return Err(invalid());
        }
        return Ok((
            Targets {
                receipt: None,
                native: native.resources,
                endpoints: native.endpoints,
                port_endpoints: BTreeMap::new(),
                pids: native.pids,
                pending_ports: false,
            },
            false,
        ));
    }
    let (receipt, root) = load_at(directory(candidate, run)?, run, engine.incarnation())?;
    let targets = Targets {
        receipt: Some(receipt),
        native: BTreeMap::new(),
        endpoints: BTreeMap::new(),
        port_endpoints: BTreeMap::new(),
        pids: BTreeMap::new(),
        pending_ports: false,
    };
    let receipt = targets.receipt.as_ref().expect("compose receipt");
    // The startup lease holder may inspect exactly the generation reported
    // ready by its scheduler. Standalone publishers still require a ready graph.
    let admitted = match ready_service {
        Some((service, id)) => {
            // A start that returned at started (`started-observed`) still
            // publishes each service as it becomes ready.
            (matches!(super::start_phase(receipt), "preparing" | "restoring")
                || (receipt.phase == "ready-observed" && receipt.extending.contains(service)))
                && services.len() == 1
                && services.contains(service)
                && receipt
                    .resources
                    .get(&format!("container:{service}"))
                    .is_some_and(|r| r.id.as_deref() == Some(id) && r.phase == "started")
        }
        None => receipt.phase == "ready-observed",
    };
    let ready = admitted
        && !root.join("state.pending").exists()
        && !root.join("state.pending").is_symlink()
        && startup::require_dependency_rebind_complete(&root, receipt).is_ok();
    Ok((targets, ready))
}

fn selected_network_resources<'a>(
    receipt: &'a Receipt,
    services: &BTreeSet<&str>,
) -> Vec<(&'a str, &'a Resource)> {
    let selected = services
        .iter()
        .filter_map(|name| receipt.resources.get(&format!("container:{name}")))
        .map(|resource| resource.networks.as_deref())
        .collect::<Option<Vec<_>>>()
        .map(|networks| networks.into_iter().flatten().collect::<BTreeSet<_>>());
    receipt
        .resources
        .iter()
        .filter(|(_, resource)| {
            resource.kind == Kind::Network
                && selected
                    .as_ref()
                    .is_none_or(|keys| keys.contains(&resource.key))
        })
        .map(|(key, resource)| (key.as_str(), resource))
        .collect()
}

fn selected_container_resources<'a>(
    receipt: &'a Receipt,
    services: &BTreeSet<&'a str>,
) -> Vec<(&'a str, &'a Resource)> {
    services
        .iter()
        .filter_map(|service| {
            let resource = receipt
                .resources
                .get(&format!("container:{service}"))
                .filter(|r| r.kind == Kind::Container && r.key == *service && r.id.is_some())?;
            Some((*service, resource))
        })
        .collect()
}

fn inspect_targets_scoped_serial(
    candidate: &Candidate,
    engine: &impl Inspection,
    run: &str,
    services: &BTreeSet<&str>,
    ready_service: Option<(&str, &str)>,
) -> Result<Targets, CandidateError> {
    let (mut targets, ready) =
        load_admitted_targets(candidate, engine, run, services, ready_service)?;
    if !ready {
        return Ok(targets);
    }
    let acc = {
        let receipt = targets.receipt.as_ref().expect("compose receipt");
        let networks = selected_network_resources(receipt, services)
            .into_iter()
            .map(|(key, resource)| {
                Ok((key.to_owned(), inspect_resource(engine, receipt, resource)?))
            })
            .collect::<Result<BTreeMap<_, _>, CandidateError>>()?;
        let boot = engine.boot_id()?;
        let ctx = TargetRecordContext {
            receipt,
            networks: &networks,
            boot,
            ready_scoped: ready_service.is_some(),
        };
        let mut acc = TargetAccumulator::default();
        for (service, resource) in selected_container_resources(receipt, services) {
            let Some(value) = inspect_resource(engine, receipt, resource)? else {
                continue;
            };
            let observation = probes::observe(engine, receipt, service, &value)?;
            acc.record_service(&ctx, resource, &value, observation)?;
        }
        acc
    };
    acc.apply_to(&mut targets);
    Ok(targets)
}

enum TargetFetchTask<'a> {
    Network {
        index: usize,
        resource: &'a Resource,
    },
    Container {
        index: usize,
        resource: &'a Resource,
    },
    ProbeExec {
        index: usize,
        service: &'a str,
    },
    ProbeStatus {
        index: usize,
        container_id: &'a str,
    },
}

enum TargetFetchOutcome {
    Network(usize, Result<Option<Value>, CandidateError>),
    Container(usize, Result<Option<Value>, CandidateError>),
    ProbeExec(usize, Result<Option<Value>, CandidateError>),
    ProbeStatus(usize, Result<Option<String>, CandidateError>),
}

fn run_target_fetch_task(
    engine: &(impl Inspection + Sync),
    receipt: &Receipt,
    task: &TargetFetchTask<'_>,
) -> TargetFetchOutcome {
    match *task {
        TargetFetchTask::Network { index, resource } => {
            TargetFetchOutcome::Network(index, inspect_resource(engine, receipt, resource))
        }
        TargetFetchTask::Container { index, resource } => {
            TargetFetchOutcome::Container(index, inspect_resource(engine, receipt, resource))
        }
        TargetFetchTask::ProbeExec { index, service } => {
            TargetFetchOutcome::ProbeExec(index, probes::exec(engine, receipt, service))
        }
        TargetFetchTask::ProbeStatus {
            index,
            container_id,
        } => TargetFetchOutcome::ProbeStatus(index, engine.probe_status(container_id)),
    }
}

/// Inspect bridge target networks, containers, and probe state.
///
/// When `parallel` is true, flattens all read-only Docker HTTP GETs (selected
/// networks, selected containers, plus probe exec and status archive reads for
/// probed services with an active `exec_id`) into bounded concurrent waves of
/// [`crate::project::execution::MAX_WAVE_CONCURRENCY`]. Results are reassembled
/// in deterministic network-then-service order with identical fail-closed error
/// precedence to [`inspect_targets_scoped_serial`].
fn inspect_targets_scoped_parallel(
    candidate: &Candidate,
    engine: &(impl Inspection + Sync),
    run: &str,
    services: &BTreeSet<&str>,
    ready_service: Option<(&str, &str)>,
    parallel: bool,
) -> Result<Targets, CandidateError> {
    if !parallel {
        return inspect_targets_scoped_serial(candidate, engine, run, services, ready_service);
    }
    let (mut targets, ready) =
        load_admitted_targets(candidate, engine, run, services, ready_service)?;
    if !ready {
        return Ok(targets);
    }
    let acc = {
        let receipt = targets.receipt.as_ref().expect("compose receipt");
        let network_resources = selected_network_resources(receipt, services);
        let container_resources = selected_container_resources(receipt, services);
        let mut tasks = Vec::with_capacity(network_resources.len() + container_resources.len() * 3);
        for (index, &(_, resource)) in network_resources.iter().enumerate() {
            tasks.push(TargetFetchTask::Network { index, resource });
        }
        for (index, &(service, resource)) in container_resources.iter().enumerate() {
            tasks.push(TargetFetchTask::Container { index, resource });
            if receipt
                .probes
                .get(service)
                .is_some_and(|probe| probe.exec_id.is_some())
                && let Some(container_id) = resource.id.as_deref()
            {
                tasks.push(TargetFetchTask::ProbeExec { index, service });
                tasks.push(TargetFetchTask::ProbeStatus {
                    index,
                    container_id,
                });
            }
        }
        let mut network_results: Vec<Option<Result<Option<Value>, CandidateError>>> =
            (0..network_resources.len()).map(|_| None).collect();
        let mut container_results: Vec<Option<Result<Option<Value>, CandidateError>>> =
            (0..container_resources.len()).map(|_| None).collect();
        let mut exec_results: Vec<Option<Result<Option<Value>, CandidateError>>> =
            (0..container_resources.len()).map(|_| None).collect();
        let mut sample_results: Vec<Option<Result<Option<String>, CandidateError>>> =
            (0..container_resources.len()).map(|_| None).collect();

        for chunk in tasks.chunks(crate::project::execution::MAX_WAVE_CONCURRENCY) {
            let outcomes: Vec<TargetFetchOutcome> = if chunk.len() == 1 {
                vec![run_target_fetch_task(engine, receipt, &chunk[0])]
            } else {
                std::thread::scope(|scope| {
                    let handles: Vec<_> = chunk
                        .iter()
                        .map(|task| {
                            scope.spawn(move || run_target_fetch_task(engine, receipt, task))
                        })
                        .collect();
                    handles
                        .into_iter()
                        .zip(chunk.iter())
                        .map(|(handle, task)| {
                            handle.join().unwrap_or_else(|_| {
                                let failure = error(
                                    "graph_inspect",
                                    "Bridge target inspection worker terminated unexpectedly.",
                                );
                                match *task {
                                    TargetFetchTask::Network { index, .. } => {
                                        TargetFetchOutcome::Network(index, Err(failure))
                                    }
                                    TargetFetchTask::Container { index, .. } => {
                                        TargetFetchOutcome::Container(index, Err(failure))
                                    }
                                    TargetFetchTask::ProbeExec { index, .. } => {
                                        TargetFetchOutcome::ProbeExec(index, Err(failure))
                                    }
                                    TargetFetchTask::ProbeStatus { index, .. } => {
                                        TargetFetchOutcome::ProbeStatus(index, Err(failure))
                                    }
                                }
                            })
                        })
                        .collect()
                })
            };
            for outcome in outcomes {
                match outcome {
                    TargetFetchOutcome::Network(index, res) => network_results[index] = Some(res),
                    TargetFetchOutcome::Container(index, res) => {
                        container_results[index] = Some(res);
                    }
                    TargetFetchOutcome::ProbeExec(index, res) => exec_results[index] = Some(res),
                    TargetFetchOutcome::ProbeStatus(index, res) => {
                        sample_results[index] = Some(res);
                    }
                }
            }
        }

        let mut networks = BTreeMap::new();
        for ((key, _), result) in network_resources.iter().zip(network_results) {
            let value = result.expect("network result")?;
            networks.insert((*key).to_owned(), value);
        }
        let boot = engine.boot_id()?;
        let ctx = TargetRecordContext {
            receipt,
            networks: &networks,
            boot,
            ready_scoped: ready_service.is_some(),
        };
        let mut acc = TargetAccumulator::default();
        for (svc_index, (service, resource)) in container_resources.into_iter().enumerate() {
            let Some(value) = container_results[svc_index]
                .take()
                .expect("container result")?
            else {
                continue;
            };
            let exec_res = exec_results[svc_index].take().unwrap_or(Ok(None));
            let sample_res = sample_results[svc_index].take().unwrap_or(Ok(None));
            let observation =
                probes::observe_prefetched(receipt, service, &value, exec_res, sample_res)?;
            acc.record_service(&ctx, resource, &value, observation)?;
        }
        acc
    };
    acc.apply_to(&mut targets);
    Ok(targets)
}

fn inspect_targets_scoped_engine(
    candidate: &Candidate,
    engine: &Engine<'_>,
    run: &str,
    services: &BTreeSet<&str>,
    ready_service: Option<(&str, &str)>,
) -> Result<Targets, CandidateError> {
    inspect_targets_scoped_parallel(
        candidate,
        engine,
        run,
        services,
        ready_service,
        !engine.is_fixture_active(),
    )
}

#[cfg(all(not(test), target_os = "macos"))]
fn inspect_targets_scoped(
    candidate: &Candidate,
    engine: &Engine<'_>,
    run: &str,
    services: &BTreeSet<&str>,
    ready_service: Option<(&str, &str)>,
) -> Result<Targets, CandidateError> {
    inspect_targets_scoped_engine(candidate, engine, run, services, ready_service)
}

#[cfg(test)]
fn inspect_targets_scoped(
    candidate: &Candidate,
    engine: &impl Inspection,
    run: &str,
    services: &BTreeSet<&str>,
    ready_service: Option<(&str, &str)>,
) -> Result<Targets, CandidateError> {
    inspect_targets_scoped_serial(candidate, engine, run, services, ready_service)
}

/// Do not make an established publisher depend on the identity of a network
/// that only belongs to an incomplete extension.
#[cfg(target_os = "macos")]
fn inspect_selected_networks(
    engine: &Engine<'_>,
    receipt: &Receipt,
    services: &BTreeSet<&str>,
) -> Result<BTreeMap<String, Option<Value>>, CandidateError> {
    let resources = selected_network_resources(receipt, services);
    if engine.is_fixture_active() || resources.len() <= 1 {
        return resources
            .into_iter()
            .map(|(key, resource)| {
                Ok((key.to_owned(), inspect_resource(engine, receipt, resource)?))
            })
            .collect();
    }
    let mut networks = BTreeMap::new();
    for chunk in resources.chunks(crate::project::execution::MAX_WAVE_CONCURRENCY) {
        let results: Vec<Result<Option<Value>, CandidateError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|&(_, resource)| {
                    scope.spawn(move || inspect_resource(engine, receipt, resource))
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle.join().unwrap_or_else(|_| {
                        Err(error(
                            "graph_inspect",
                            "Network inspection worker terminated unexpectedly.",
                        ))
                    })
                })
                .collect()
        });
        for ((key, _), result) in chunk.iter().zip(results) {
            networks.insert((*key).to_owned(), result?);
        }
    }
    Ok(networks)
}

fn matches_endpoint(a: &Assignment, e: &GuestEndpoint, boot: &str) -> bool {
    a.boot_id == boot
        && a.generation == e.generation
        && a.container_id == e.container_id
        && a.network_id == e.network_id
}
fn load_store(
    candidate: &Candidate,
    engine: &Engine<'_>,
    allow_pending: bool,
) -> Result<Store, CandidateError> {
    if let Some(intent) = engine.guest().bridge_intent() {
        return read_owner_registry(
            candidate,
            engine.guest().incarnation(),
            intent.slots,
            allow_pending,
        );
    }
    let root = root(candidate);
    let empty = || Store {
        version: 1,
        owner: engine.guest().incarnation().into(),
        slots: BTreeMap::new(),
        next_launch_serial: 0,
    };
    if !root.try_exists().map_err(state::io)? && !root.is_symlink() {
        return Ok(empty());
    }
    state::check_private_directory(&root)?;
    if !allow_pending
        && (root.join("state.pending").exists() || root.join("state.pending").is_symlink())
    {
        return Err(error(
            "bridge_journal_uncertain",
            "Reconcile the interrupted bridge reservation journal before reuse or cleanup.",
        ));
    }
    let path = root.join("state.json");
    let store = if path.try_exists().map_err(state::io)? || path.is_symlink() {
        state::read_bounded(&path, 65536)?
    } else {
        empty()
    };
    validate(
        &store,
        engine.guest().incarnation(),
        engine.guest().bridge_intent().map_or(0, |b| b.slots),
    )?;
    Ok(store)
}

#[cfg(target_os = "macos")]
pub(super) fn check_extension_capacity(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
    resuming: &BTreeSet<String>,
    requested: usize,
) -> Result<(), CandidateError> {
    let resumed_demand = resuming
        .iter()
        .map(|service| {
            let resource = &receipt.resources[&format!("container:{service}")];
            resource.loopback_ports.len() + usize::from(resource.routing.is_some())
        })
        .sum::<usize>();
    let requested = requested + resumed_demand;
    if requested == 0 {
        return Ok(());
    }
    let store = load_store(candidate, engine, false)?;
    let capacity = engine.guest().bridge_intent().map_or(0, |b| b.slots);
    let occupied = store
        .slots
        .values()
        .filter(|assignment| {
            assignment.run != receipt.run || !resuming.contains(&assignment.service)
        })
        .count();
    check_free_capacity(capacity, occupied, requested)
}

#[cfg(any(test, target_os = "macos"))]
fn check_free_capacity(
    capacity: u8,
    reserved: usize,
    requested: usize,
) -> Result<(), CandidateError> {
    let free = usize::from(capacity).saturating_sub(reserved);
    if requested > free {
        return Err(error(
            "bridge_capacity_exhausted",
            format!(
                "Selected services need {requested} application bridge sockets, but the running pool has {free} free. No services were started."
            ),
        ));
    }
    Ok(())
}
fn save(candidate: &Candidate, store: &Store) -> Result<(), CandidateError> {
    let root = root(candidate);
    state::private_directory(&root)?;
    state::write(&root.join("state.json"), store)
}

pub struct ReserveBridgeOptions<'a> {
    pub run: &'a str,
    pub service: &'a str,
    pub slot: u8,
    pub expected_generation: &'a str,
}

/// Foreground route admission may select a fixed slot or ask the provider to
/// choose one while holding its pool-wide mutation lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteSlot {
    Auto,
    Explicit(u8),
}

#[cfg(any(test, target_os = "macos"))]
#[derive(Debug)]
pub(in crate::provider::graph) struct ReservedRoute {
    pub slot: u8,
    pub assignment: Assignment,
}

#[cfg(any(test, target_os = "macos"))]
fn select_route_slots(
    store: &Store,
    requested: &BTreeMap<String, RouteSlot>,
    capacity: u8,
    run: &str,
) -> Result<BTreeMap<String, u8>, CandidateError> {
    let mut used = store
        .slots
        .keys()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    let mut selected = BTreeMap::new();
    for (service, choice) in requested {
        if store.slots.values().any(|assignment| {
            assignment.run == run
                && assignment.service == *service
                && assignment.loopback_port.is_none()
        }) {
            return Err(error(
                "bridge_slot_busy",
                "The service is already reserved; no reassignment was attempted.",
            ));
        }
        if let RouteSlot::Explicit(slot) = choice {
            if *slot >= capacity {
                return Err(error(
                    "bridge_capacity",
                    "Requested socket slot is outside this pool's capacity.",
                ));
            }
            if !used.insert(*slot) {
                return Err(error(
                    "bridge_slot_busy",
                    "The slot is already reserved; no reassignment was attempted.",
                ));
            }
            selected.insert(service.clone(), *slot);
        }
    }
    for (service, choice) in requested {
        if *choice == RouteSlot::Auto {
            let slot = (0..capacity).find(|slot| !used.contains(slot)).ok_or_else(|| {
                error(
                    "bridge_capacity_exhausted",
                    "No free application bridge socket remains in this pool; no routes were reserved.",
                )
            })?;
            used.insert(slot);
            selected.insert(service.clone(), slot);
        }
    }
    Ok(selected)
}

#[cfg(test)]
fn reserve_selected(
    candidate: &Candidate,
    mut store: Store,
    requested: &BTreeMap<String, RouteSlot>,
    capacity: u8,
    run: &str,
    boot_id: &str,
    endpoints: &BTreeMap<String, GuestEndpoint>,
) -> Result<BTreeMap<String, ReservedRoute>, CandidateError> {
    let reserved = add_routes(&mut store, requested, capacity, run, boot_id, endpoints)?;
    validate(&store, &store.owner, capacity)?;
    save(candidate, &store)?;
    Ok(reserved)
}

/// Adds the complete route set to `store` in memory; the caller validates and saves.
#[cfg(any(test, target_os = "macos"))]
fn add_routes(
    store: &mut Store,
    requested: &BTreeMap<String, RouteSlot>,
    capacity: u8,
    run: &str,
    boot_id: &str,
    endpoints: &BTreeMap<String, GuestEndpoint>,
) -> Result<BTreeMap<String, ReservedRoute>, CandidateError> {
    let selected = select_route_slots(store, requested, capacity, run)?;
    let mut reserved = BTreeMap::new();
    for (service, slot) in selected {
        let endpoint = endpoints.get(&service).ok_or_else(|| {
            error(
                "bridge_endpoint_unavailable",
                "A committed healthy guest endpoint is required.",
            )
        })?;
        let assignment = Assignment {
            reservation: probes::token()?,
            run: run.into(),
            service: service.clone(),
            generation: endpoint.generation.clone(),
            container_id: endpoint.container_id.clone(),
            network_id: endpoint.network_id.clone(),
            boot_id: boot_id.into(),
            phase: "reserved".into(),
            relay: None,
            loopback_port: None,
        };
        store.slots.insert(slot, assignment.clone());
        reserved.insert(service, ReservedRoute { slot, assignment });
    }
    Ok(reserved)
}

/// Reserved bridges of one publication batch: routes by service, loopback
/// publications by reviewed host port.
#[cfg(any(test, target_os = "macos"))]
#[derive(Debug, Default)]
pub(in crate::provider::graph) struct Reserved {
    pub routes: BTreeMap<String, ReservedRoute>,
    pub ports: BTreeMap<u16, ReservedRoute>,
}

/// Reserve the complete route set and one bridge per declared loopback
/// publication against one validated graph snapshot, in one durable registry
/// update under the provider lease. Any refusal, including capacity and
/// `bridge_endpoint_pending`, writes no assignments and starts no relays.
#[cfg(target_os = "macos")]
pub(in crate::provider::graph) fn reserve_publications(
    candidate: &Candidate,
    receipt: &Receipt,
    requested: &BTreeMap<String, RouteSlot>,
    deadline: std::time::Instant,
    check: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<Reserved, CandidateError> {
    if requested.len() > 32 {
        return Err(invalid());
    }
    let engine = Engine::connect_for_start(
        candidate,
        super::super::engine::ConnectionMode::Cleanup,
        deadline,
        check,
    )?;
    let capacity = engine
        .guest()
        .bridge_intent()
        .ok_or_else(|| {
            error(
                "bridge_unavailable",
                "The pool has no application bridge capacity.",
            )
        })?
        .slots;
    let snapshot = inspect_using(candidate, &engine, &receipt.run)?;
    if snapshot.receipt.owner != receipt.owner
        || snapshot.receipt.plan_id != receipt.plan_id
        || snapshot.receipt.namespace != receipt.namespace
        || snapshot.receipt.phase != "ready-observed"
    {
        return Err(error(
            "bridge_generation_stale",
            "The reviewed graph changed before bridge reservation.",
        ));
    }
    let store = load_store(candidate, &engine, false)?;
    reserve_all(
        candidate,
        store,
        requested,
        capacity,
        &Observed {
            receipt: &snapshot.receipt,
            endpoints: &snapshot.guest_endpoints,
            port_endpoints: &snapshot.port_endpoints,
            observations: &snapshot.observations,
            boot_id: engine.guest().boot_id(),
        },
    )
}

/// Reserve the one route of a native-format run under the provider lease.
///
/// The fence is [`native_targets`]: a committed ready run whose
/// routed service is owned, running and ready. Any refusal writes no
/// assignment and starts no relay; the caller's cleanup releases a reserved slot.
#[cfg(all(target_os = "macos", feature = "native-config-plan"))]
pub(in crate::provider::graph) fn reserve_native_route(
    candidate: &Candidate,
    run: &str,
    service: &str,
    deadline: std::time::Instant,
    check: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<ReservedRoute, CandidateError> {
    let engine = Engine::connect_for_start(
        candidate,
        super::super::engine::ConnectionMode::Cleanup,
        deadline,
        check,
    )?;
    let capacity = engine
        .guest()
        .bridge_intent()
        .ok_or_else(|| {
            error(
                "bridge_unavailable",
                "The pool has no application bridge capacity.",
            )
        })?
        .slots;
    let targets =
        inspect_targets_scoped(candidate, &engine, run, &BTreeSet::from([service]), None)?;
    if targets.receipt.is_some()
        || targets
            .resource(service)
            .is_none_or(|resource| resource.routing.is_none())
    {
        return Err(invalid());
    }
    let mut store = load_store(candidate, &engine, false)?;
    let mut reserved = add_routes(
        &mut store,
        &BTreeMap::from([(service.to_owned(), RouteSlot::Auto)]),
        capacity,
        run,
        engine.guest().boot_id(),
        &targets.endpoints,
    )?;
    validate(&store, &store.owner, capacity)?;
    save(candidate, &store)?;
    reserved.remove(service).ok_or_else(invalid)
}

/// The parts of one validated snapshot that a reservation reads.
#[cfg(any(test, target_os = "macos"))]
struct Observed<'a> {
    receipt: &'a Receipt,
    endpoints: &'a BTreeMap<String, GuestEndpoint>,
    port_endpoints: &'a BTreeMap<String, GuestEndpoint>,
    observations: &'a BTreeMap<String, Value>,
    boot_id: &'a str,
}

/// Reserve and start only the service named by the scheduler's ready event.
/// The scheduler keeps its provider lease throughout inspection and mutation.
#[cfg(target_os = "macos")]
pub(super) fn admit_ready_service(
    engine: &Engine<'_>,
    run: &str,
    service: &str,
    container_id: &str,
    route: Option<RouteSlot>,
) -> Result<Vec<(u8, Assignment)>, CandidateError> {
    let candidate = engine.guest().candidate();
    let scope = Some((service, container_id));
    let mut targets =
        inspect_targets_scoped_engine(candidate, engine, run, &BTreeSet::from([service]), scope)?;
    if targets.pending_ports {
        return Err(error(
            "bridge_endpoint_pending",
            "A published port waits for its container's healthcheck; no ports were reserved.",
        ));
    }
    let key = format!("container:{service}");
    let receipt = targets.receipt.as_mut().ok_or_else(invalid)?;
    receipt.resources.retain(|name, _| name == &key);
    let receipt = targets.receipt.as_ref().ok_or_else(invalid)?;
    let requested = BTreeMap::from_iter(route.map(|slot| (service.to_owned(), slot)));
    let capacity = engine.guest().bridge_intent().ok_or_else(invalid)?.slots;
    let mut store = load_store(candidate, engine, false)?;
    // Stage the slot reservations in memory and let `start_selected` commit them
    // together with the `starting` relay launch intents in a single fsynced write
    // before any guest relay effect occurs.
    let reserved = stage_reservations(
        &mut store,
        &requested,
        capacity,
        &Observed {
            receipt,
            endpoints: &targets.endpoints,
            port_endpoints: &targets.port_endpoints,
            observations: &BTreeMap::new(),
            boot_id: engine.guest().boot_id(),
        },
    )?;
    let selected = reserved
        .routes
        .values()
        .chain(reserved.ports.values())
        .map(|route| (route.slot, route.assignment.reservation.as_str()))
        .collect::<Vec<_>>();
    if selected.is_empty() {
        return Ok(Vec::new());
    }
    let (digest, input) = relay::payload()?;
    start_selected(
        candidate,
        engine,
        &LeasedRelays {
            candidate,
            engine,
            input: &input,
        },
        &mut store,
        StartSelection {
            run,
            selected: &selected,
            ready_service: scope,
            initial_targets: Some(&targets),
        },
        &digest,
    )
}

#[cfg(any(test, target_os = "macos"))]
fn stage_reservations(
    store: &mut Store,
    requested: &BTreeMap<String, RouteSlot>,
    capacity: u8,
    observed: &Observed<'_>,
) -> Result<Reserved, CandidateError> {
    let mut reserved = Reserved::default();
    if !requested.is_empty() {
        reserved.routes = add_routes(
            store,
            requested,
            capacity,
            &observed.receipt.run,
            observed.boot_id,
            observed.endpoints,
        )?;
    }
    reserved.ports = add_loopback_ports(
        store,
        capacity,
        observed.receipt,
        observed.port_endpoints,
        observed.observations,
        observed.boot_id,
    )?;
    if reserved.routes.is_empty() && reserved.ports.is_empty() {
        return Ok(reserved);
    }
    validate(store, &store.owner, capacity)?;
    Ok(reserved)
}

#[cfg(any(test, target_os = "macos"))]
fn reserve_all(
    candidate: &Candidate,
    mut store: Store,
    requested: &BTreeMap<String, RouteSlot>,
    capacity: u8,
    observed: &Observed<'_>,
) -> Result<Reserved, CandidateError> {
    let reserved = stage_reservations(&mut store, requested, capacity, observed)?;
    if reserved.routes.is_empty() && reserved.ports.is_empty() {
        return Ok(reserved);
    }
    save(candidate, &store)?;
    Ok(reserved)
}

/// Loopback publications alone; kept for the native fixtures that reserve them. Those fixtures
/// are built only with the environment launcher feature, so this is too.
#[cfg(all(test, target_os = "macos", feature = "environment-launcher"))]
pub(in crate::provider::graph) fn reserve_loopback_ports(
    candidate: &Candidate,
    receipt: &Receipt,
) -> Result<BTreeMap<u16, ReservedRoute>, CandidateError> {
    reserve_publications(
        candidate,
        receipt,
        &BTreeMap::new(),
        std::time::Instant::now() + super::super::lifecycle::STARTUP_LEASE_WAIT,
        &|| Ok(()),
    )
    .map(|reserved| reserved.ports)
}

/// A container whose own healthcheck is still `starting` has no committed port
/// endpoint yet, but may still become ready within the caller's startup deadline;
/// `started` readiness does not wait for health. Every other missing endpoint is
/// a refusal the caller must not wait out.
#[cfg(any(test, target_os = "macos"))]
fn loopback_endpoint_pending(observation: Option<&Value>) -> bool {
    observation.and_then(|value| serde_json::from_value::<Observation>(value.clone()).ok())
        == Some(Observation::Running {
            health: Health::Starting,
        })
}

/// Keys of `port_endpoints` are [`port_endpoint_key`]s; `observations` are keyed
/// like `receipt.resources`. Refusal writes no assignments. A missing endpoint
/// is `bridge_endpoint_pending` only while its container's health is starting.
#[cfg(test)]
fn reserve_loopback_selected(
    candidate: &Candidate,
    mut store: Store,
    capacity: u8,
    receipt: &Receipt,
    port_endpoints: &BTreeMap<String, GuestEndpoint>,
    observations: &BTreeMap<String, Value>,
    boot_id: &str,
) -> Result<BTreeMap<u16, ReservedRoute>, CandidateError> {
    let reserved = add_loopback_ports(
        &mut store,
        capacity,
        receipt,
        port_endpoints,
        observations,
        boot_id,
    )?;
    if reserved.is_empty() {
        return Ok(reserved);
    }
    validate(&store, &store.owner, capacity)?;
    save(candidate, &store)?;
    Ok(reserved)
}

/// Adds one bridge per declared loopback publication to `store` in memory; the
/// caller validates and saves.
#[cfg(any(test, target_os = "macos"))]
fn add_loopback_ports(
    store: &mut Store,
    capacity: u8,
    receipt: &Receipt,
    port_endpoints: &BTreeMap<String, GuestEndpoint>,
    observations: &BTreeMap<String, Value>,
    boot_id: &str,
) -> Result<BTreeMap<u16, ReservedRoute>, CandidateError> {
    let run = &receipt.run;
    let mut used = store
        .slots
        .keys()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    let mut reserved = BTreeMap::new();
    for (key, resource) in receipt
        .resources
        .iter()
        .filter(|(_, r)| r.kind == Kind::Container)
    {
        for port in &resource.loopback_ports {
            if store.slots.values().any(|a| {
                a.run == *run
                    && a.service == resource.key
                    && a.loopback_port.map(|p| p.host_port) == Some(port.host_port)
            }) {
                return Err(error(
                    "bridge_slot_busy",
                    "The published port is already reserved; no reassignment was attempted.",
                ));
            }
            let endpoint = port_endpoints
                .get(&port_endpoint_key(&resource.key, port.target))
                .ok_or_else(|| {
                    if loopback_endpoint_pending(observations.get(key)) {
                        error(
                            "bridge_endpoint_pending",
                            "A published port waits for its container's healthcheck; no ports were reserved.",
                        )
                    } else {
                        error(
                            "bridge_endpoint_unavailable",
                            "A published port requires a running, ready owned container endpoint.",
                        )
                    }
                })?;
            let slot = (0..capacity).find(|slot| !used.contains(slot)).ok_or_else(|| {
                error(
                    "bridge_capacity_exhausted",
                    "No free application bridge socket remains in this pool; no ports were reserved.",
                )
            })?;
            used.insert(slot);
            let assignment = Assignment {
                reservation: probes::token()?,
                run: run.clone(),
                service: resource.key.clone(),
                generation: endpoint.generation.clone(),
                container_id: endpoint.container_id.clone(),
                network_id: endpoint.network_id.clone(),
                boot_id: boot_id.into(),
                phase: "reserved".into(),
                relay: None,
                loopback_port: Some(*port),
            };
            store.slots.insert(slot, assignment.clone());
            reserved.insert(port.host_port, ReservedRoute { slot, assignment });
        }
    }
    Ok(reserved)
}
pub fn reserve_bridge(
    candidate: &Candidate,
    options: ReserveBridgeOptions<'_>,
) -> Result<Assignment, CandidateError> {
    if !hex(options.expected_generation, 64) {
        return Err(error(
            "bridge_generation",
            "Expected a current 64-character endpoint generation.",
        ));
    }
    let engine = Engine::connect_cleanup(candidate)?;
    let capacity = engine
        .guest()
        .bridge_intent()
        .ok_or_else(|| {
            error(
                "bridge_unavailable",
                "The pool has no application bridge capacity.",
            )
        })?
        .slots;
    if options.slot >= capacity {
        return Err(error(
            "bridge_capacity",
            "Requested socket slot is outside this pool's capacity.",
        ));
    }
    let snapshot = inspect_using(candidate, &engine, options.run)?;
    let endpoint = snapshot
        .guest_endpoints
        .get(options.service)
        .ok_or_else(|| {
            error(
                "bridge_endpoint_unavailable",
                "A committed healthy guest endpoint is required.",
            )
        })?;
    if endpoint.generation != options.expected_generation {
        return Err(error(
            "bridge_generation_stale",
            "Endpoint generation changed; inspect before reserving again.",
        ));
    }
    let mut store = load_store(candidate, &engine, false)?;
    if store.slots.contains_key(&options.slot)
        || store.slots.values().any(|a| {
            a.run == options.run && a.service == options.service && a.loopback_port.is_none()
        })
    {
        return Err(error(
            "bridge_slot_busy",
            "The slot or service is already reserved; no reassignment was attempted.",
        ));
    }
    let assignment = Assignment {
        reservation: probes::token()?,
        run: options.run.into(),
        service: options.service.into(),
        generation: endpoint.generation.clone(),
        container_id: endpoint.container_id.clone(),
        network_id: endpoint.network_id.clone(),
        boot_id: engine.guest().boot_id().into(),
        phase: "reserved".into(),
        relay: None,
        loopback_port: None,
    };
    store.slots.insert(options.slot, assignment.clone());
    save(candidate, &store)?;
    Ok(assignment)
}
pub fn start_bridge(
    candidate: &Candidate,
    run: &str,
    slot: u8,
    reservation: &str,
) -> Result<Assignment, CandidateError> {
    let mut started = start_bridges(
        candidate,
        run,
        &[(slot, reservation)],
        std::time::Instant::now() + super::super::lifecycle::STARTUP_LEASE_WAIT,
        &|| Ok(()),
    )?;
    started.pop().map(|(_, a)| a).ok_or_else(invalid)
}

/// Start the relays of several reserved slots of one run under one provider
/// lease. See [`start_selected`] for the fences and durable phases.
pub(in crate::provider::graph) fn start_bridges(
    candidate: &Candidate,
    run: &str,
    selected: &[(u8, &str)],
    deadline: std::time::Instant,
    check: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<Vec<(u8, Assignment)>, CandidateError> {
    if selected.is_empty()
        || selected.len() > 32
        || selected
            .iter()
            .any(|(_, reservation)| !hex(reservation, 32))
    {
        return Err(invalid());
    }
    let (digest, input) = relay::payload()?;
    let engine = Engine::connect_for_start(
        candidate,
        super::super::engine::ConnectionMode::Allocation,
        deadline,
        check,
    )?;
    let mut store = load_store(candidate, &engine, false)?;
    start_selected(
        candidate,
        &engine,
        &LeasedRelays {
            candidate,
            engine: &engine,
            input: &input,
        },
        &mut store,
        StartSelection {
            run,
            selected,
            ready_service: None,
            initial_targets: None,
        },
        &digest,
    )
}

/// Guest effects of a relay batch; the caller holds the provider lease throughout.
trait RelayGuest {
    fn boot_id(&self) -> &str;
    /// Start ticks of each process, in order.
    fn target_starts(&self, pids: &[u32]) -> Result<Vec<u64>, CandidateError>;
    /// Start every relay; all must confirm `running`.
    fn start_relays(&self, selected: &[(u8, &Assignment)]) -> Result<(), CandidateError>;
    /// The ordinary durable stop of one started slot.
    fn stop_slot(&self, store: &mut Store, slot: u8) -> Result<(), CandidateError>;
    /// Inspect fenced targets for the selected services. Production leased relays
    /// override this to overlap read-only Docker inspection calls via `Engine`.
    fn inspect_targets_scoped(
        &self,
        candidate: &Candidate,
        inspection: &impl Inspection,
        run: &str,
        services: &BTreeSet<&str>,
        ready_service: Option<(&str, &str)>,
    ) -> Result<Targets, CandidateError> {
        inspect_targets_scoped_serial(candidate, inspection, run, services, ready_service)
    }
}

struct LeasedRelays<'a, 'e> {
    candidate: &'a Candidate,
    engine: &'a Engine<'e>,
    input: &'a str,
}

impl RelayGuest for LeasedRelays<'_, '_> {
    fn boot_id(&self) -> &str {
        self.engine.guest().boot_id()
    }
    fn target_starts(&self, pids: &[u32]) -> Result<Vec<u64>, CandidateError> {
        relay::target_starts(self.engine, pids)
    }
    fn start_relays(&self, selected: &[(u8, &Assignment)]) -> Result<(), CandidateError> {
        relay::start_all(self.engine, selected, self.input)
    }
    fn stop_slot(&self, store: &mut Store, slot: u8) -> Result<(), CandidateError> {
        stop_slot(self.candidate, self.engine, store, slot)
    }
    fn inspect_targets_scoped(
        &self,
        candidate: &Candidate,
        _inspection: &impl Inspection,
        run: &str,
        services: &BTreeSet<&str>,
        ready_service: Option<(&str, &str)>,
    ) -> Result<Targets, CandidateError> {
        inspect_targets_scoped_engine(candidate, self.engine, run, services, ready_service)
    }
}

/// The per-slot sequence of the former single start, applied to the whole batch:
///
/// 1. fence: every target is current (else refuse; nothing written);
/// 2. read each target's start ticks (one guest call);
/// 3. fence again, so each pid belongs to the fenced generation (else refuse);
/// 4. record every relay intent as `starting` (one journal save) before any effect;
/// 5. start every relay (one guest call);
/// 6. fence again: current slots become `running`; a slot whose target changed is
///    stopped through the ordinary durable stop, and the batch refuses.
///
/// A refusal after step 4 leaves every intent recorded for the caller's cleanup,
/// exactly as a refused single start did.
struct StartSelection<'a> {
    run: &'a str,
    selected: &'a [(u8, &'a str)],
    ready_service: Option<(&'a str, &'a str)>,
    /// Targets already inspected under the same exclusive provider lease right before
    /// reserving these slots; skips an immediate duplicate Docker inspection round-trip.
    initial_targets: Option<&'a Targets>,
}

fn start_selected(
    candidate: &Candidate,
    inspection: &impl Inspection,
    guest: &impl RelayGuest,
    store: &mut Store,
    selection: StartSelection<'_>,
    digest: &str,
) -> Result<Vec<(u8, Assignment)>, CandidateError> {
    let StartSelection {
        run,
        selected,
        ready_service,
        initial_targets,
    } = selection;
    let inspect = |services: &std::collections::BTreeSet<&str>| {
        guest.inspect_targets_scoped(candidate, inspection, run, services, ready_service)
    };
    let mut picked = BTreeMap::new();
    for (slot, reservation) in selected {
        let a = store
            .slots
            .get(slot)
            .filter(|a| a.run == run && a.reservation == *reservation && a.phase == "reserved")
            .ok_or_else(|| {
                error(
                    "bridge_reservation_changed",
                    "Expected an exact reserved slot; no launch was replayed.",
                )
            })?;
        if picked.insert(*slot, a.clone()).is_some() {
            return Err(invalid());
        }
    }
    let services = picked
        .values()
        .map(|a| a.service.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let boot = guest.boot_id();
    let stale = |targets: &Targets| {
        picked
            .iter()
            .filter(|(_, a)| !targets.current(a, boot))
            .map(|(slot, _)| *slot)
            .collect::<Vec<_>>()
    };
    let inspected;
    let fenced = match initial_targets {
        Some(targets) => targets,
        None => {
            inspected = inspect(&services)?;
            &inspected
        }
    };
    if !stale(fenced).is_empty() {
        return Err(error(
            "bridge_generation_stale",
            "Endpoint changed before relay startup.",
        ));
    }
    let pids = picked
        .values()
        .map(|a| fenced.pids.get(&a.service).copied())
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| error("bridge_target", "Target has no live process identity."))?;
    let starts = guest.target_starts(&pids)?;
    if starts.len() != pids.len() {
        return Err(error(
            "bridge_target",
            "Cannot establish target process identity.",
        ));
    }
    if !stale(&inspect(&services)?).is_empty() {
        return Err(error(
            "bridge_generation_stale",
            "Endpoint changed during target verification.",
        ));
    }
    if store
        .next_launch_serial
        .checked_add(picked.len() as u64)
        .is_none_or(|last| last > i64::MAX as u64)
    {
        return Err(error(
            "bridge_serial_exhausted",
            "Bridge launch serials are exhausted; no launch was attempted.",
        ));
    }
    for ((slot, a), (pid, start)) in picked.iter().zip(pids.into_iter().zip(starts)) {
        let port = fenced.endpoint(a).expect("fenced endpoint").port;
        store.next_launch_serial += 1;
        let entry = store.slots.get_mut(slot).expect("picked slot");
        entry.relay = Some(relay::Relay {
            transport: relay::Transport::ReservationV1,
            launch_serial: store.next_launch_serial,
            binary_sha256: digest.into(),
            target_pid: pid,
            target_start: start,
            port,
        });
        entry.phase = "starting".into();
    }
    save(candidate, store)?;
    let launched = picked
        .keys()
        .map(|slot| (*slot, &store.slots[slot]))
        .collect::<Vec<_>>();
    guest.start_relays(&launched)?;
    let changed = stale(&inspect(&services)?);
    for slot in picked.keys().filter(|slot| !changed.contains(slot)) {
        store.slots.get_mut(slot).expect("picked slot").phase = "running".into();
    }
    if changed.is_empty() {
        save(candidate, store)?;
    } else {
        // Each stop saves the store, which also commits the running phases above.
        for slot in &changed {
            guest.stop_slot(store, *slot)?;
        }
        return Err(error(
            "bridge_generation_stale",
            "Endpoint changed during startup; relay was stopped.",
        ));
    }
    Ok(picked
        .keys()
        .map(|slot| (*slot, store.slots[slot].clone()))
        .collect())
}
/// A loopback publication bridge authorizes exactly its reviewed host port over
/// TCP, forwarding to its reviewed target; never hostnames or another port.
fn validate_loopback_publication(
    resource: &Resource,
    loopback: LoopbackPort,
    upstream_port: u16,
    host_port: Option<u16>,
    hostnames: &[String],
) -> Result<(), CandidateError> {
    if !resource.loopback_ports.contains(&loopback)
        || upstream_port != loopback.target
        || host_port != Some(loopback.host_port)
        || !hostnames.is_empty()
    {
        return Err(error(
            "graph_port_publication",
            "Publication differs from the graph's declared loopback port.",
        ));
    }
    Ok(())
}
/// Declared routes authorize only their complete hostname set over Unix
/// publication. Legacy un-enrolled services retain the existing publication API.
fn validate_route_publication(
    routing: Option<&crate::project::RoutingPlan>,
    upstream_port: u16,
    host_port: Option<u16>,
    hostnames: &[String],
) -> Result<(), CandidateError> {
    let Some(routing) = routing else {
        return Ok(());
    };
    let refused = || {
        error(
            "graph_route_publication",
            "Publication differs from the graph's declared route.",
        )
    };
    if host_port.is_some()
        || upstream_port != routing.port
        || routing.port == 0
        || hostnames.is_empty()
        || hostnames.len() > 8
    {
        return Err(refused());
    }
    let mut names = std::collections::BTreeSet::new();
    for name in hostnames {
        let normalized =
            super::super::publication::normalize_hostname(name).map_err(|_| refused())?;
        if !names.insert(normalized) {
            return Err(refused());
        }
    }
    if names.into_iter().collect::<Vec<_>>() != routing.hostnames {
        return Err(refused());
    }
    Ok(())
}
/// How long a publisher child waits for the provider lease. A foreground owner
/// starts every child of a batch at once; they take the lease in turn.
const PUBLISH_LEASE_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
const PUBLISH_LEASE_POLL: std::time::Duration = std::time::Duration::from_millis(5);

/// Takes the provider lease, waiting only while another holder has it.
/// Acquisition admits nothing; every check below runs after it.
fn connect_waiting(candidate: &Candidate) -> Result<Engine<'_>, CandidateError> {
    let deadline = std::time::Instant::now() + PUBLISH_LEASE_WAIT;
    loop {
        match Engine::connect(candidate) {
            Err(error) if error.code == "provider_busy" && std::time::Instant::now() < deadline => {
                std::thread::sleep(PUBLISH_LEASE_POLL);
            }
            outcome => return outcome,
        }
    }
}

/// Publisher child: under the provider lease, fence the one target, confirm its
/// relay and launch (exec) the host publication.
pub fn publish_bridge(
    candidate: &Candidate,
    run: &str,
    slot: u8,
    reservation: &str,
    port: Option<u16>,
    hostnames: &[String],
) -> Result<(), CandidateError> {
    let engine = connect_waiting(candidate)?;
    let upstream = publication_upstream(&engine, run, slot, reservation, port, hostnames, None)?;
    super::super::publication::launch(
        candidate,
        super::super::publication::Launch {
            owner: engine.guest().incarnation(),
            run,
            reservation,
            slot,
            port,
            hostnames,
            upstream: &upstream,
        },
    )
}

fn validate_publication_upstream(
    engine: &Engine<'_>,
    resource: &Resource,
    slot: u8,
    a: &Assignment,
    port: Option<u16>,
    hostnames: &[String],
) -> Result<std::path::PathBuf, CandidateError> {
    if a.phase != "running"
        || !a
            .relay
            .as_ref()
            .is_some_and(|r| r.transport == relay::Transport::ReservationV1)
        || resource.kind != Kind::Container
        || resource.key != a.service
    {
        return Err(invalid());
    }
    let upstream_port = a.relay.as_ref().ok_or_else(invalid)?.port;
    match a.loopback_port {
        Some(loopback) => {
            validate_loopback_publication(resource, loopback, upstream_port, port, hostnames)?;
            super::super::publication::require_loopback_port_free(loopback.host_port)?;
        }
        None => {
            validate_route_publication(resource.routing.as_ref(), upstream_port, port, hostnames)?
        }
    }
    Ok(engine.guest().engine_socket()?.with_file_name(
        std::path::Path::new(&engine.guest().socket_layout().bridge(slot))
            .file_name()
            .expect("fixed bridge basename"),
    ))
}

/// Validate publication intent and resolve the host upstream socket for a slot just
/// admitted under the caller's exclusive provider lease. Callers still run full
/// [`publication_upstream`] revalidation before authorizing the publisher child.
#[cfg(target_os = "macos")]
pub(super) fn prepare_publication_upstream(
    engine: &Engine<'_>,
    resource: &Resource,
    slot: u8,
    assignment: &Assignment,
    port: Option<u16>,
    hostnames: &[String],
) -> Result<std::path::PathBuf, CandidateError> {
    validate_publication_upstream(engine, resource, slot, assignment, port, hostnames)
}

/// Revalidate the exact frontend and relay under the caller's provider lease.
pub(super) fn publication_upstream(
    engine: &Engine<'_>,
    run: &str,
    slot: u8,
    reservation: &str,
    port: Option<u16>,
    hostnames: &[String],
    ready_service: Option<(&str, &str)>,
) -> Result<std::path::PathBuf, CandidateError> {
    publication_upstream_checked(
        engine,
        run,
        slot,
        reservation,
        port,
        hostnames,
        ready_service,
        true,
    )
}

/// Revalidate a slot just admitted by [`admit_ready_service`] under the same
/// held exclusive provider lease before authorizing the host publisher child.
///
/// Must ONLY be called within the same exclusive provider lease immediately
/// after [`admit_ready_service`] returned this slot (callers outside that
/// admission boundary must use [`publication_upstream`]). Re-reads the host
/// bridge store, re-inspects the live container target and `boot_id`
/// (`targets.current`), and re-validates the upstream socket path, owner, port
/// and hostnames, while skipping the redundant second guest
/// `relay::operate("inspect")` exec immediately after `admit_ready_service`
/// confirmed the relay PID, start ticks, binary inode, socket inode and
/// `"running"` status under the same lease.
#[cfg(target_os = "macos")]
pub(super) fn publication_upstream_admitted(
    engine: &Engine<'_>,
    run: &str,
    slot: u8,
    reservation: &str,
    port: Option<u16>,
    hostnames: &[String],
    ready_service: Option<(&str, &str)>,
) -> Result<std::path::PathBuf, CandidateError> {
    publication_upstream_checked(
        engine,
        run,
        slot,
        reservation,
        port,
        hostnames,
        ready_service,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn verify_publication_upstream_revalidation<F>(
    store: &Store,
    run: &str,
    slot: u8,
    reservation: &str,
    boot_id: &str,
    recheck_guest_relay: bool,
    inspect_targets: impl FnOnce(&Assignment) -> Result<Targets, CandidateError>,
    inspect_relay: F,
) -> Result<(Assignment, Targets), CandidateError>
where
    F: FnOnce(&Assignment) -> Result<String, CandidateError>,
{
    let a = store
        .slots
        .get(&slot)
        .filter(|a| {
            a.run == run
                && a.reservation == reservation
                && a.phase == "running"
                && a.relay
                    .as_ref()
                    .is_some_and(|r| r.transport == relay::Transport::ReservationV1)
        })
        .ok_or_else(invalid)?
        .clone();
    let targets = inspect_targets(&a)?;
    if !targets.current(&a, boot_id) {
        return Err(invalid());
    }
    if recheck_guest_relay && inspect_relay(&a)? != "running" {
        return Err(invalid());
    }
    Ok((a, targets))
}

#[allow(clippy::too_many_arguments)]
fn publication_upstream_checked(
    engine: &Engine<'_>,
    run: &str,
    slot: u8,
    reservation: &str,
    port: Option<u16>,
    hostnames: &[String],
    ready_service: Option<(&str, &str)>,
    recheck_guest_relay: bool,
) -> Result<std::path::PathBuf, CandidateError> {
    let candidate = engine.guest().candidate();
    let store = load_store(candidate, engine, false)?;
    let (a, targets) = if recheck_guest_relay && !engine.is_fixture_active() {
        let a = store
            .slots
            .get(&slot)
            .filter(|a| {
                a.run == run
                    && a.reservation == reservation
                    && a.phase == "running"
                    && a.relay
                        .as_ref()
                        .is_some_and(|r| r.transport == relay::Transport::ReservationV1)
            })
            .ok_or_else(invalid)?;
        let services = std::collections::BTreeSet::from([a.service.as_str()]);
        let (targets_res, relay_res) = std::thread::scope(|scope| {
            let relay_handle = scope.spawn(|| relay::operate(engine, slot, a, "inspect", None));
            let targets_res =
                inspect_targets_scoped_engine(candidate, engine, run, &services, ready_service);
            let relay_res = relay_handle.join().unwrap_or_else(|_| Err(invalid()));
            (targets_res, relay_res)
        });
        verify_publication_upstream_revalidation(
            &store,
            run,
            slot,
            reservation,
            engine.guest().boot_id(),
            true,
            |_| targets_res,
            |_| relay_res,
        )?
    } else {
        verify_publication_upstream_revalidation(
            &store,
            run,
            slot,
            reservation,
            engine.guest().boot_id(),
            recheck_guest_relay,
            |a| {
                let services = std::collections::BTreeSet::from([a.service.as_str()]);
                inspect_targets_scoped_engine(candidate, engine, run, &services, ready_service)
            },
            |a| relay::operate(engine, slot, a, "inspect", None),
        )?
    };
    let resource = targets.resource(&a.service).ok_or_else(invalid)?;
    validate_publication_upstream(engine, resource, slot, &a, port, hostnames)
}

fn stop_slot(
    candidate: &Candidate,
    engine: &Engine<'_>,
    store: &mut Store,
    slot: u8,
) -> Result<(), CandidateError> {
    stop_slot_fenced(candidate, engine, store, slot, &|| Ok(()), &|| Ok(()))
}
fn stop_slot_fenced(
    candidate: &Candidate,
    engine: &Engine<'_>,
    store: &mut Store,
    slot: u8,
    fence: &dyn Fn() -> Result<(), CandidateError>,
    finish_partial: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    fence()?;
    let a = store.slots.get(&slot).expect("selected slot");
    super::super::publication::release(
        candidate,
        engine.guest().incarnation(),
        Some((&a.run, &a.reservation)),
    )?;
    fence()?;
    if a.relay.is_none() {
        return Ok(());
    }
    if a.boot_id != engine.guest().boot_id() {
        // Guest allocations are boot-local tmpfs; an audited new boot has no old processes.
        store.slots.get_mut(&slot).expect("selected slot").phase = "stopped".into();
        return save(candidate, store);
    }
    if a.phase != "stopped" {
        store.slots.get_mut(&slot).expect("selected slot").phase = "stopping".into();
        save(candidate, store)?;
        fence()?;
        relay::operate(engine, slot, &store.slots[&slot], "stop", None)?;
        #[cfg(test)]
        fault_pause(
            &directory(candidate, &store.slots[&slot].run)?,
            &store.slots[&slot].run,
            "bridge-normalization-after-guest-stop",
        )?;
        fence()?;
        store.slots.get_mut(&slot).expect("selected slot").phase = "stopped".into();
        save(candidate, store)?;
    }
    fence()?;
    finish_partial()?;
    fence()?;
    relay::operate(engine, slot, &store.slots[&slot], "remove", None)?;
    fence()
}
pub fn inspect_bridges(candidate: &Candidate, run: &str) -> Result<Value, CandidateError> {
    let engine = Engine::connect_cleanup(candidate)?;
    inspect_bridges_using(candidate, &engine, run)
}

pub(super) fn inspect_bridges_using(
    candidate: &Candidate,
    engine: &Engine<'_>,
    run: &str,
) -> Result<Value, CandidateError> {
    let store = load_store(candidate, engine, false)?;
    // A native-format run is fenced from its own journal; a Compose-format run
    // from its validated snapshot, as before.
    let services = store
        .slots
        .values()
        .filter(|a| a.run == run)
        .map(|a| a.service.as_str())
        .collect::<BTreeSet<_>>();
    let native = native_targets(candidate, engine, run, &services)?;
    let snapshot = match native {
        Some(_) => None,
        None => Some(inspect_using(candidate, engine, run)?),
    };
    let boot_id = engine.guest().boot_id();
    let owned: Vec<(u8, &Assignment)> = store
        .slots
        .iter()
        .filter(|(_, a)| a.run == run)
        .map(|(slot, a)| (*slot, a))
        .collect();
    let inspect_indices: Vec<usize> = owned
        .iter()
        .enumerate()
        .filter_map(|(idx, (_, a))| {
            (a.relay.is_some() && a.boot_id == boot_id && a.phase != "stopped").then_some(idx)
        })
        .collect();
    let mut statuses: Vec<Option<Result<String, CandidateError>>> =
        (0..owned.len()).map(|_| None).collect();
    if engine.is_fixture_active() || inspect_indices.len() <= 1 {
        for idx in inspect_indices {
            let (slot, a) = owned[idx];
            statuses[idx] = Some(relay::operate(engine, slot, a, "inspect", None));
        }
    } else {
        for chunk in inspect_indices.chunks(crate::project::execution::MAX_WAVE_CONCURRENCY) {
            let results: Vec<(usize, Result<String, CandidateError>)> =
                std::thread::scope(|scope| {
                    let handles: Vec<_> = chunk
                        .iter()
                        .map(|&idx| {
                            let (slot, a) = owned[idx];
                            scope.spawn(move || {
                                (idx, relay::operate(engine, slot, a, "inspect", None))
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .zip(chunk.iter())
                        .map(|(handle, &idx)| {
                            handle.join().unwrap_or_else(|_| {
                                (
                                    idx,
                                    Err(error(
                                        "bridge_relay",
                                        "Bridge relay inspection worker terminated unexpectedly.",
                                    )),
                                )
                            })
                        })
                        .collect()
                });
            for (idx, result) in results {
                statuses[idx] = Some(result);
            }
        }
    }
    let slots = owned
        .into_iter()
        .zip(statuses)
        .map(|((slot, a), status)| {
            let endpoint = match (&native, &snapshot) {
                (Some(native), _) => native.endpoints.get(&a.service),
                (None, Some(snapshot)) => bridge_endpoint(snapshot, a),
                (None, None) => None,
            };
            let current = endpoint.is_some_and(|e| matches_endpoint(a, e, boot_id));
            let status = match status {
                Some(res) => res?,
                None => "not-running".into(),
            };
            Ok((
                slot.to_string(),
                json!({
                    "assignment": a,
                    "current": current,
                    "relay_started": status == "running",
                    "relay_status": status
                }),
            ))
        })
        .collect::<Result<BTreeMap<_, _>, CandidateError>>()?;
    Ok(json!({"run":run,"slots":slots,"scope":"graph-owned-guest-relay"}))
}

pub fn release_bridge(
    candidate: &Candidate,
    run: &str,
    slot: u8,
    reservation: &str,
) -> Result<Value, CandidateError> {
    if !hex(reservation, 32) {
        return Err(invalid());
    }
    let engine = Engine::connect_cleanup(candidate)?;
    load(candidate, &engine, run)?;
    let mut store = load_store(candidate, &engine, false)?;
    let owned = store
        .slots
        .get(&slot)
        .is_some_and(|a| a.run == run && a.reservation == reservation);
    if !owned {
        return Err(error(
            "bridge_reservation_changed",
            "The selected reservation is absent or has changed; nothing was released.",
        ));
    }
    stop_slot(candidate, &engine, &mut store, slot)?;
    store.slots.remove(&slot);
    save(candidate, &store)?;
    Ok(json!({"run":run,"slot":slot,"released":reservation,"relay_started":false}))
}
struct GuestReleasePlan {
    run: String,
    selected: Vec<u8>,
    stopping: Vec<u8>,
    removing: Vec<u8>,
}

/// Guest relay teardown deferred until after host publications are retired and
/// durable `stopping` state is recorded in `bridges/store.json`.
///
/// The caller must hold the exclusive provider lease across [`begin_release_run`]
/// and [`finish_release_run`], and must not mutate `bridges/store.json` while
/// [`finish_release_run`] runs.
pub(super) struct PendingGuestRelease {
    store: Store,
    plan: GuestReleasePlan,
}

/// Phase 1 of [`release_run`]: retire all host publications for `receipt.run`
/// and durably record `stopping` for same-boot guest relays before any guest
/// container stop begins. Returns `Some(pending)` when guest relay `stop`/
/// `remove` work remains; returns `None` when no guest work is needed (in which
/// case any host-only slots are already dropped from `bridges/store.json`).
pub(super) fn begin_release_run(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
) -> Result<Option<PendingGuestRelease>, CandidateError> {
    let mut store = load_store(candidate, engine, false)?;
    let selected = owned_slots(&store, &receipt.run);
    let plan = begin_release_slots_in_place(
        candidate,
        &LeasedRelease { candidate, engine },
        &mut store,
        &receipt.run,
        selected,
    )?;
    Ok(plan.map(|plan| PendingGuestRelease { store, plan }))
}

/// Phase 2 of [`release_run`]: stop and remove the guest relays captured by
/// [`begin_release_run`] and drop their slots from `bridges/store.json`.
/// Disjoint from `state.json`, `shutdown.json`, and Docker container stops, so
/// live-owner cleanup may overlap this phase with container stop under the
/// exclusive provider lease.
pub(super) fn finish_release_run(
    candidate: &Candidate,
    engine: &Engine<'_>,
    mut pending: PendingGuestRelease,
) -> Result<(), CandidateError> {
    finish_release_slots_in_place(
        candidate,
        &LeasedRelease { candidate, engine },
        &mut pending.store,
        &pending.plan,
    )
}

/// Releases every assignment under the Compose-format receipt's run id.
///
/// A native-format run can hold a slot under an id only if it was reserved
/// while no Compose journal existed for that id (`native::journal::reserve`),
/// and from then on a Compose-format graph with that id cannot be created
/// (`native_journal_exists` at the journal's creation). Before HACK-2908 no
/// native-format run could hold a slot at all. So no slot of a native-format
/// run can share its id with a Compose-format receipt, and this release
/// needs no further ownership check.
pub(super) fn release_run(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
) -> Result<(), CandidateError> {
    let mut store = load_store(candidate, engine, false)?;
    release_selected(
        candidate,
        &LeasedRelease { candidate, engine },
        &mut store,
        &receipt.run,
    )
}

/// Whether no bridge slot names this run, read from the pool owner's store
/// without the run's own fence: a native-format run of an ended boot has none
/// (its journal is of another boot). The caller holds the provider lease.
#[cfg(all(target_os = "macos", feature = "native-config-plan"))]
pub(super) fn run_unassigned(
    candidate: &Candidate,
    engine: &Engine<'_>,
    run: &str,
) -> Result<bool, CandidateError> {
    Ok(load_store(candidate, engine, false)?
        .slots
        .values()
        .all(|assignment| assignment.run != run))
}

/// Release the route bridge of a native-format run: only an assignment of
/// this run id that names the routed service and that exact owned container.
/// Ownership is read from the assignment itself, never from which journal
/// exists, so a slot another graph holds under the same id is left alone.
/// The caller holds the provider lease and has authenticated the native
/// journal the service and container id come from.
#[cfg(feature = "native-config-plan")]
pub(super) fn release_native_route(
    candidate: &Candidate,
    engine: &Engine<'_>,
    run: &str,
    service: &str,
    container_id: &str,
) -> Result<(), CandidateError> {
    let mut store = load_store(candidate, engine, false)?;
    let selected = store
        .slots
        .iter()
        .filter(|(_, assignment)| {
            assignment.run == run
                && assignment.service == service
                && assignment.container_id == container_id
                && assignment.loopback_port.is_none()
        })
        .map(|(slot, _)| *slot)
        .collect();
    release_slots(
        candidate,
        &LeasedRelease { candidate, engine },
        &mut store,
        run,
        selected,
    )
}

#[cfg(target_os = "macos")]
pub(super) fn release_extension(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
    services: &BTreeSet<String>,
) -> Result<(), CandidateError> {
    let mut store = load_store(candidate, engine, false)?;
    let selected = store
        .slots
        .iter()
        .filter_map(|(slot, assignment)| {
            (assignment.run == receipt.run && services.contains(&assignment.service))
                .then_some(*slot)
        })
        .collect();
    release_slots(
        candidate,
        &LeasedRelease { candidate, engine },
        &mut store,
        &receipt.run,
        selected,
    )
}

/// Effects of releasing one run's bridges; the caller holds the provider lease.
trait ReleaseGuest {
    fn boot_id(&self) -> &str;
    /// Retire the host publications of these reservations of `run`.
    fn release_publications(
        &self,
        run: &str,
        reservations: &std::collections::BTreeSet<&str>,
    ) -> Result<(), CandidateError>;
    /// `stop` or `remove` every selected relay; each must confirm.
    fn relays(&self, action: &str, selected: &[(u8, &Assignment)]) -> Result<(), CandidateError>;
    /// Test pause point between the guest stop and its durable `stopped` phase.
    fn after_guest_stop(&self, run: &str) -> Result<(), CandidateError>;
}

struct LeasedRelease<'a, 'e> {
    candidate: &'a Candidate,
    engine: &'a Engine<'e>,
}

impl ReleaseGuest for LeasedRelease<'_, '_> {
    fn boot_id(&self) -> &str {
        self.engine.guest().boot_id()
    }
    fn release_publications(
        &self,
        run: &str,
        reservations: &std::collections::BTreeSet<&str>,
    ) -> Result<(), CandidateError> {
        super::super::publication::release_reservations(
            self.candidate,
            self.engine.guest().incarnation(),
            run,
            reservations,
        )
    }
    fn relays(&self, action: &str, selected: &[(u8, &Assignment)]) -> Result<(), CandidateError> {
        relay::operate_all(self.engine, selected, action, None)
    }
    fn after_guest_stop(&self, _run: &str) -> Result<(), CandidateError> {
        #[cfg(test)]
        fault_pause(
            &directory(self.candidate, _run)?,
            _run,
            "bridge-normalization-after-guest-stop",
        )?;
        Ok(())
    }
}

/// [`stop_slot`] for every slot of one run, phase by phase instead of slot by
/// slot. Each slot passes through the same durable phases in the same order:
///
/// 1. host publications retired (all at once, before any guest effect);
/// 2. `stopping` recorded for every same-boot relay (one save); a relay from an
///    earlier guest boot is recorded `stopped`, since boot-local guest state is gone;
/// 3. every same-boot relay stopped (one guest call), then `stopped` (one save);
/// 4. every same-boot allocation removed (one guest call);
/// 5. every slot of the run dropped from the registry (one save).
///
/// A refusal leaves each slot at its last recorded phase. Stop and remove are
/// idempotent per slot, so the next release resumes from there, as before.
fn release_selected(
    candidate: &Candidate,
    guest: &impl ReleaseGuest,
    store: &mut Store,
    run: &str,
) -> Result<(), CandidateError> {
    let selected = owned_slots(store, run);
    release_slots(candidate, guest, store, run, selected)
}

fn begin_release_slots_in_place(
    candidate: &Candidate,
    guest: &impl ReleaseGuest,
    store: &mut Store,
    run: &str,
    selected: Vec<u8>,
) -> Result<Option<GuestReleasePlan>, CandidateError> {
    if selected.is_empty() {
        return Ok(None);
    }
    let reservations = selected
        .iter()
        .map(|slot| store.slots[slot].reservation.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    guest.release_publications(run, &reservations)?;
    let boot = guest.boot_id().to_owned();
    let mut stopping = Vec::new();
    let mut removing = Vec::new();
    let mut changed = false;
    for slot in &selected {
        let a = store.slots.get_mut(slot).expect("owned slot");
        if a.relay.is_none() {
            continue;
        }
        if a.boot_id != boot {
            changed |= a.phase != "stopped";
            a.phase = "stopped".into();
            continue;
        }
        if a.phase != "stopped" {
            a.phase = "stopping".into();
            changed = true;
            stopping.push(*slot);
        }
        removing.push(*slot);
    }
    if stopping.is_empty() && removing.is_empty() {
        for slot in &selected {
            store.slots.remove(slot);
        }
        save(candidate, store)?;
        return Ok(None);
    }
    if changed {
        save(candidate, store)?;
    }
    Ok(Some(GuestReleasePlan {
        run: run.to_owned(),
        selected,
        stopping,
        removing,
    }))
}

fn finish_release_slots_in_place(
    candidate: &Candidate,
    guest: &impl ReleaseGuest,
    store: &mut Store,
    plan: &GuestReleasePlan,
) -> Result<(), CandidateError> {
    if !plan.stopping.is_empty() {
        let batch = plan
            .stopping
            .iter()
            .map(|slot| (*slot, &store.slots[slot]))
            .collect::<Vec<_>>();
        guest.relays("stop", &batch)?;
        guest.after_guest_stop(&plan.run)?;
        for slot in &plan.stopping {
            store.slots.get_mut(slot).expect("owned slot").phase = "stopped".into();
        }
        save(candidate, store)?;
    }
    if !plan.removing.is_empty() {
        let batch = plan
            .removing
            .iter()
            .map(|slot| (*slot, &store.slots[slot]))
            .collect::<Vec<_>>();
        guest.relays("remove", &batch)?;
    }
    for slot in &plan.selected {
        store.slots.remove(slot);
    }
    save(candidate, store)
}

fn release_slots(
    candidate: &Candidate,
    guest: &impl ReleaseGuest,
    store: &mut Store,
    run: &str,
    selected: Vec<u8>,
) -> Result<(), CandidateError> {
    if let Some(plan) = begin_release_slots_in_place(candidate, guest, store, run, selected)? {
        finish_release_slots_in_place(candidate, guest, store, &plan)?;
    }
    Ok(())
}

fn owned_slots(store: &Store, run: &str) -> Vec<u8> {
    store
        .slots
        .iter()
        .filter(|(_, assignment)| assignment.run == run)
        .map(|(slot, _)| *slot)
        .collect()
}
pub fn reconcile_bridges(candidate: &Candidate, run: &str) -> Result<Value, CandidateError> {
    let engine = Engine::connect_cleanup(candidate)?;
    load(candidate, &engine, run)?;
    load_store(candidate, &engine, true)?;
    let root = root(candidate);
    let retained = if root.exists() {
        journal::retain_file(&root, "state.pending", "reservation-recovery", 65536)?
    } else {
        None
    };
    Ok(json!({"retained":retained,"replayed":false,"scope":"journal-preservation-only"}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extension_counts_free_pool_sockets_before_any_effect() {
        assert!(check_free_capacity(8, 5, 3).is_ok());
        let refused = check_free_capacity(8, 6, 3).unwrap_err();
        assert_eq!(refused.code, "bridge_capacity_exhausted");
        assert!(refused.message.contains("has 2 free"));
    }

    #[test]
    fn fresh_registry_is_exclusive_and_lost_registry_stays_unknown() {
        let fixture = super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&fixture.0).unwrap();
        let owner = "a".repeat(32);
        assert!(read_owner_registry(&candidate, &owner, 2, false).is_err());
        initialize_registry(&candidate, &owner, 2).unwrap();
        let store = read_owner_registry(&candidate, &owner, 2, false).unwrap();
        assert!(store.slots.is_empty());
        assert_eq!(store.owner, owner);
        assert!(initialize_registry(&candidate, &owner, 2).is_err());
        assert!(read_owner_registry(&candidate, &"b".repeat(32), 2, false).is_err());
        fs::remove_file(root(&candidate).join("state.json")).unwrap();
        assert!(read_owner_registry(&candidate, &owner, 2, false).is_err());
        assert!(initialize_registry(&candidate, &owner, 2).is_err());
    }

    #[test]
    fn pending_corrupt_and_aliased_registry_are_not_overwritten() {
        use std::os::unix::fs::symlink;
        let fixture = super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&fixture.0).unwrap();
        let owner = "a".repeat(32);
        assert!(initialize_registry(&candidate, "bad", 2).is_err());
        assert!(!root(&candidate).exists());
        initialize_registry(&candidate, &owner, 2).unwrap();
        let state_path = root(&candidate).join("state.json");
        let before = fs::read(&state_path).unwrap();
        fs::write(root(&candidate).join("state.pending"), b"pending").unwrap();
        assert!(read_owner_registry(&candidate, &owner, 2, false).is_err());
        assert_eq!(fs::read(&state_path).unwrap(), before);
        fs::remove_file(root(&candidate).join("state.pending")).unwrap();
        fs::write(&state_path, b"corrupt").unwrap();
        assert!(read_owner_registry(&candidate, &owner, 2, false).is_err());
        assert!(initialize_registry(&candidate, &owner, 2).is_err());
        fs::remove_dir_all(root(&candidate)).unwrap();
        symlink(fixture.0.join("missing"), root(&candidate)).unwrap();
        assert!(initialize_registry(&candidate, &owner, 2).is_err());
    }

    fn fixture() -> Store {
        Store {
            version: 1,
            owner: "owner".into(),
            next_launch_serial: 0,
            slots: BTreeMap::from([(
                0,
                Assignment {
                    loopback_port: None,
                    reservation: "a".repeat(32),
                    run: "b".repeat(32),
                    service: "web".into(),
                    generation: "c".repeat(64),
                    container_id: "d".repeat(64),
                    network_id: "e".repeat(64),
                    boot_id: "12345678-1234-1234-1234-123456789abc".into(),
                    phase: "reserved".into(),
                    relay: None,
                },
            )]),
        }
    }
    #[test]
    fn a_start_counts_only_the_slots_other_runs_hold() {
        // Project A's run holds slots 0..3 (fixture slot 0 plus two more).
        let mut store = fixture();
        let a = "b".repeat(32);
        for slot in [1, 2] {
            let mut held = store.slots[&0].clone();
            held.reservation = format!("{slot:032x}");
            held.service = format!("web-{slot}");
            store.slots.insert(slot, held);
        }
        validate(&store, "owner", 32).unwrap();
        let before = serde_json::to_value(&store).unwrap();
        // B's 6 routes and 3 ports fit beside A in a 32-slot pool, exactly up to the edge.
        check_free_slots(&store, 32, 9, None).unwrap();
        check_free_slots(&store, 32, 29, None).unwrap();
        // One more is refused early, and the check changes nothing A holds.
        assert_eq!(
            check_free_slots(&store, 32, 30, None).unwrap_err().code,
            "bridge_capacity_exhausted"
        );
        assert_eq!(
            check_free_slots(&store, 12, 10, None).unwrap_err().code,
            "bridge_capacity_exhausted"
        );
        assert_eq!(serde_json::to_value(&store).unwrap(), before);
        // A restore of A itself keeps its own slots available.
        check_free_slots(&store, 12, 12, Some(&a)).unwrap();
        // Released slots return to the pool.
        store.slots.retain(|_, held| held.run != a);
        check_free_slots(&store, 12, 12, None).unwrap();
    }
    #[test]
    fn append_credits_only_selected_publications_on_the_same_run() {
        let mut store = fixture();
        let run = store.slots[&0].run.clone();
        let mut sibling = store.slots[&0].clone();
        sibling.service = "sibling".into();
        store.slots.insert(1, sibling);
        let mut demand = BridgeDemand {
            run: Some(run),
            services: BTreeMap::from([("web".into(), 1), ("new".into(), 2)]),
        };
        assert_eq!(demand.total().unwrap().slots, 3);
        assert_eq!(demand.additional_slots(&store), 2);
        assert_eq!(
            require_available(3, store.slots.len(), demand.additional_slots(&store))
                .unwrap_err()
                .code,
            "bridge_capacity_exhausted"
        );
        require_available(4, store.slots.len(), demand.additional_slots(&store)).unwrap();
        demand.run = Some("f".repeat(32));
        assert_eq!(demand.additional_slots(&store), 3);
    }

    #[test]
    fn loopback_bridges_coexist_with_routes_but_own_one_host_port_each() {
        let mut store = fixture();
        let loopback = |host_port, target| {
            let mut a = store.slots[&0].clone();
            a.reservation = format!("{host_port:032x}");
            a.loopback_port = Some(LoopbackPort { host_port, target });
            a
        };
        let first = loopback(8787, 3000);
        let second = loopback(8788, 3000);
        store.slots.insert(1, first.clone());
        store.slots.insert(2, second);
        validate(&store, "owner", 4).unwrap();
        // The route bridge for the same service still counts as that service's route.
        let requests = BTreeMap::from([("web".into(), RouteSlot::Auto)]);
        assert_eq!(
            select_route_slots(&store, &requests, 4, &"b".repeat(32))
                .unwrap_err()
                .code,
            "bridge_slot_busy"
        );
        store.slots.remove(&0);
        assert_eq!(
            select_route_slots(&store, &requests, 4, &"b".repeat(32)).unwrap()["web"],
            0
        );
        let mut duplicate = first.clone();
        duplicate.reservation = "f".repeat(32);
        store.slots.insert(3, duplicate);
        assert!(validate(&store, "owner", 4).is_err());
        store.slots.remove(&3);
        let mut zero = first;
        zero.reservation = "e".repeat(32);
        zero.loopback_port = Some(LoopbackPort {
            host_port: 9999,
            target: 0,
        });
        store.slots.insert(3, zero);
        assert!(validate(&store, "owner", 4).is_err());
    }
    #[test]
    fn loopback_publication_authorizes_only_its_reviewed_port_and_target() {
        let port = LoopbackPort {
            host_port: 8787,
            target: 3000,
        };
        let resource = Resource {
            routing: None,
            loopback_ports: vec![port],
            networks: None,
            outbound: false,
            cache: None,
            cache_provenance: None,
            disposable_caches: Vec::new(),
            restart_policy: None,
            kind: Kind::Container,
            key: "web".into(),
            name: "owned-web".into(),
            id: None,
            cleanup_observed_create: false,
            image: None,
            phase: "running".into(),
            amd64_emulation: None,
        };
        validate_loopback_publication(&resource, port, 3000, Some(8787), &[]).unwrap();
        for (upstream, host, hostnames) in [
            (3001, Some(8787), vec![]),
            (3000, Some(8788), vec![]),
            (3000, None, vec![]),
            (3000, Some(8787), vec!["web.example".to_owned()]),
        ] {
            assert_eq!(
                validate_loopback_publication(&resource, port, upstream, host, &hostnames)
                    .unwrap_err()
                    .code,
                "graph_port_publication"
            );
        }
        let undeclared = LoopbackPort {
            host_port: 9090,
            target: 3000,
        };
        assert!(
            validate_loopback_publication(&resource, undeclared, 3000, Some(9090), &[]).is_err()
        );
    }
    #[test]
    fn automatic_routes_allocate_distinct_free_slots_without_stealing_foreign_owners() {
        let store = fixture();
        let requests = BTreeMap::from([
            ("api".into(), RouteSlot::Auto),
            ("worker".into(), RouteSlot::Auto),
            ("web".into(), RouteSlot::Explicit(3)),
        ]);
        let selected = select_route_slots(&store, &requests, 4, &"f".repeat(32)).unwrap();
        assert_eq!(selected["api"], 1);
        assert_eq!(selected["worker"], 2);
        assert_eq!(selected["web"], 3);
        assert_eq!(store.slots[&0].run, "b".repeat(32));
        assert_eq!(store.slots.len(), 1);
    }
    #[test]
    fn exhausted_batch_refuses_without_changing_registry_or_partial_selection() {
        let fixture_root = super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&fixture_root.0).unwrap();
        let owner = "a".repeat(32);
        initialize_registry(&candidate, &owner, 2).unwrap();
        let mut store = fixture();
        store.owner = owner.clone();
        save(&candidate, &store).unwrap();
        let before = fs::read(root(&candidate).join("state.json")).unwrap();
        let requests = BTreeMap::from([
            ("api".into(), RouteSlot::Auto),
            ("worker".into(), RouteSlot::Auto),
        ]);
        assert_eq!(
            reserve_selected(
                &candidate,
                read_owner_registry(&candidate, &owner, 2, false).unwrap(),
                &requests,
                2,
                &"f".repeat(32),
                "12345678-1234-1234-1234-123456789abc",
                &BTreeMap::new(),
            )
            .unwrap_err()
            .code,
            "bridge_capacity_exhausted"
        );
        assert_eq!(
            fs::read(root(&candidate).join("state.json")).unwrap(),
            before
        );
    }
    #[test]
    fn loopback_reservation_waits_only_for_starting_health_and_commits_atomically() {
        let fixture_root = super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&fixture_root.0).unwrap();
        let owner = "a".repeat(32);
        let run = "f".repeat(32);
        let boot = "12345678-1234-1234-1234-123456789abc";
        initialize_registry(&candidate, &owner, 3).unwrap();
        let mut store = fixture();
        store.owner = owner.clone();
        save(&candidate, &store).unwrap();
        let before = fs::read(root(&candidate).join("state.json")).unwrap();
        let receipt: Receipt = serde_json::from_value(json!({
            "version":1,"run":run,"owner":owner,
            "namespace":"c".repeat(64),"plan_id":"d".repeat(64),
            "phase":"ready-observed","readiness":{"web":"started"},
            "resources":{"container:web":{
                "kind":"container","key":"web","name":"owned-web","id":"d".repeat(64),
                "phase":"started","loopback_ports":[{"host_port":8787,"target":3000}]
            }}
        }))
        .unwrap();
        let reserve = |endpoints: &BTreeMap<String, GuestEndpoint>, observation: Value| {
            reserve_loopback_selected(
                &candidate,
                read_owner_registry(&candidate, &owner, 3, false).unwrap(),
                3,
                &receipt,
                endpoints,
                &BTreeMap::from([("container:web".to_owned(), observation)]),
                boot,
            )
        };
        let none = BTreeMap::new();
        // `started` readiness can complete while an image healthcheck is starting:
        // that is the one refusal the foreground publisher waits out.
        for (observation, code) in [
            (
                json!({"state":"running","health":"starting"}),
                "bridge_endpoint_pending",
            ),
            (
                json!({"state":"running","health":"unhealthy"}),
                "bridge_endpoint_unavailable",
            ),
            (
                json!({"state":"exited","code":1}),
                "bridge_endpoint_unavailable",
            ),
            (json!({"state":"absent"}), "bridge_endpoint_unavailable"),
        ] {
            assert_eq!(reserve(&none, observation).unwrap_err().code, code);
            assert_eq!(
                fs::read(root(&candidate).join("state.json")).unwrap(),
                before
            );
        }
        let endpoints = BTreeMap::from([(
            port_endpoint_key("web", 3000),
            GuestEndpoint {
                generation: "c".repeat(64),
                container_id: "d".repeat(64),
                network_id: "e".repeat(64),
                address: "172.17.0.2".parse().unwrap(),
                port: 3000,
                scope: "guest-only",
                reachability: "not-probed",
            },
        )]);
        let reserved = reserve(&endpoints, json!({"state":"running","health":"healthy"})).unwrap();
        assert_eq!(reserved[&8787].slot, 1);
        let persisted = read_owner_registry(&candidate, &owner, 3, false).unwrap();
        assert_eq!(
            persisted.slots[&1].loopback_port,
            Some(LoopbackPort {
                host_port: 8787,
                target: 3000
            })
        );
        assert_eq!(persisted.slots[&1].run, run);
        assert_eq!(persisted.slots[&0].run, "b".repeat(32));
    }
    #[test]
    fn missing_ready_endpoints_refuse_new_routes_without_retiring_running_relays() {
        let fixture_root = super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&fixture_root.0).unwrap();
        let owner = "a".repeat(32);
        let run = "f".repeat(32);
        let boot = "12345678-1234-1234-1234-123456789abc";
        initialize_registry(&candidate, &owner, 3).unwrap();
        let mut store = fixture();
        store.owner = owner.clone();
        let existing = store.slots.get_mut(&0).unwrap();
        existing.phase = "running".into();
        existing.relay = Some(relay::Relay {
            transport: relay::Transport::ReservationV1,
            launch_serial: 1,
            binary_sha256: "f".repeat(64),
            target_pid: 42,
            target_start: 123,
            port: 3000,
        });
        store.next_launch_serial = 1;
        save(&candidate, &store).unwrap();
        let before = fs::read(root(&candidate).join("state.json")).unwrap();
        let requested = BTreeMap::from([
            ("api".into(), RouteSlot::Auto),
            ("web".into(), RouteSlot::Auto),
        ]);
        let endpoint = GuestEndpoint {
            generation: "c".repeat(64),
            container_id: "d".repeat(64),
            network_id: "e".repeat(64),
            address: "172.17.0.2".parse().unwrap(),
            port: 3000,
            scope: "guest-only",
            reachability: "not-probed",
        };
        let mut endpoints = BTreeMap::from([("api".into(), endpoint.clone())]);
        assert_eq!(
            reserve_selected(
                &candidate,
                read_owner_registry(&candidate, &owner, 3, false).unwrap(),
                &requested,
                3,
                &run,
                boot,
                &endpoints,
            )
            .unwrap_err()
            .code,
            "bridge_endpoint_unavailable"
        );
        assert_eq!(
            fs::read(root(&candidate).join("state.json")).unwrap(),
            before
        );
        let mut invalid = endpoint.clone();
        invalid.generation = "invalid".into();
        endpoints.insert("web".into(), invalid);
        assert_eq!(
            reserve_selected(
                &candidate,
                read_owner_registry(&candidate, &owner, 3, false).unwrap(),
                &requested,
                3,
                &run,
                boot,
                &endpoints,
            )
            .unwrap_err()
            .code,
            "bridge_assignment"
        );
        assert_eq!(
            fs::read(root(&candidate).join("state.json")).unwrap(),
            before
        );
        endpoints.insert("web".into(), endpoint);
        let reserved = reserve_selected(
            &candidate,
            read_owner_registry(&candidate, &owner, 3, false).unwrap(),
            &requested,
            3,
            &run,
            boot,
            &endpoints,
        )
        .unwrap();
        assert_eq!(reserved["api"].slot, 1);
        assert_eq!(reserved["web"].slot, 2);
        let persisted = read_owner_registry(&candidate, &owner, 3, false).unwrap();
        assert_eq!(persisted.slots.len(), 3);
        assert_eq!(persisted.slots[&0].phase, "running");
        assert_eq!(persisted.slots[&0].relay.as_ref().unwrap().launch_serial, 1);
        for (service, route) in reserved {
            assert_eq!(persisted.slots[&route.slot].run, run);
            assert_eq!(persisted.slots[&route.slot].service, service);
            assert_eq!(
                persisted.slots[&route.slot].reservation,
                route.assignment.reservation
            );
        }
        assert_eq!(persisted.slots[&0].run, "b".repeat(32));
    }
    #[test]
    fn explicit_slot_and_existing_service_conflicts_still_refuse() {
        let store = fixture();
        for (run, choice, code) in [
            ("f".repeat(32), RouteSlot::Explicit(0), "bridge_slot_busy"),
            ("f".repeat(32), RouteSlot::Explicit(2), "bridge_capacity"),
            ("b".repeat(32), RouteSlot::Auto, "bridge_slot_busy"),
        ] {
            let requests = BTreeMap::from([("web".into(), choice)]);
            assert_eq!(
                select_route_slots(&store, &requests, 2, &run)
                    .unwrap_err()
                    .code,
                code
            );
        }
    }
    #[test]
    fn retained_restore_selection_respects_current_pool_ownership() {
        let mut store = fixture();
        let requests = BTreeMap::from([("web".into(), RouteSlot::Auto)]);
        let old_slot = select_route_slots(&store, &requests, 2, &"f".repeat(32)).unwrap()["web"];
        assert_eq!(old_slot, 1);
        store.slots.remove(&0);
        store.slots.insert(1, fixture().slots[&0].clone());
        let restored = select_route_slots(&store, &requests, 2, &"f".repeat(32)).unwrap();
        assert_eq!(restored["web"], 0);
        assert_eq!(store.slots[&1].run, "b".repeat(32));
    }
    #[test]
    fn stopping_slots_stay_occupied_and_cleanup_selects_only_owned_run() {
        let mut store = fixture();
        let entry = store.slots.get_mut(&0).unwrap();
        entry.phase = "stopping".into();
        entry.relay = Some(relay::Relay {
            transport: relay::Transport::Raw,
            launch_serial: 0,
            binary_sha256: "f".repeat(64),
            target_pid: 42,
            target_start: 123,
            port: 3000,
        });
        validate(&store, "owner", 2).unwrap();
        let requests = BTreeMap::from([("web".into(), RouteSlot::Auto)]);
        assert_eq!(
            select_route_slots(&store, &requests, 2, &"f".repeat(32)).unwrap()["web"],
            1
        );
        let mut other = fixture().slots.remove(&0).unwrap();
        other.run = "f".repeat(32);
        other.reservation = "9".repeat(32);
        store.slots.insert(1, other);
        assert_eq!(owned_slots(&store, &"b".repeat(32)), vec![0]);
        assert_eq!(owned_slots(&store, &"f".repeat(32)), vec![1]);
        assert!(
            select_route_slots(&store, &requests, 2, &"e".repeat(32))
                .unwrap_err()
                .code
                == "bridge_capacity_exhausted"
        );
    }
    #[test]
    fn matching_generation_cannot_authorize_a_different_container_or_network() {
        let a = fixture().slots.remove(&0).unwrap();
        let mut endpoint = GuestEndpoint {
            generation: a.generation.clone(),
            container_id: a.container_id.clone(),
            network_id: a.network_id.clone(),
            address: "172.17.0.2".parse().unwrap(),
            port: 3000,
            scope: "guest-only",
            reachability: "not-probed",
        };
        assert!(matches_endpoint(&a, &endpoint, &a.boot_id));
        endpoint.container_id = "f".repeat(64);
        assert!(!matches_endpoint(&a, &endpoint, &a.boot_id));
        endpoint.container_id = a.container_id.clone();
        endpoint.network_id = "f".repeat(64);
        assert!(!matches_endpoint(&a, &endpoint, &a.boot_id));
        endpoint.network_id = a.network_id.clone();
        assert!(!matches_endpoint(&a, &endpoint, "other-boot"));
    }
    #[test]
    fn launch_serials_remain_monotonic_when_slots_are_empty_and_reject_reuse() {
        let mut store = fixture();
        store.next_launch_serial = 7;
        let entry = store.slots.get_mut(&0).unwrap();
        entry.phase = "starting".into();
        entry.relay = Some(relay::Relay {
            transport: relay::Transport::Raw,
            launch_serial: 7,
            binary_sha256: "f".repeat(64),
            target_pid: 42,
            target_start: 123,
            port: 3000,
        });
        validate(&store, "owner", 2).unwrap();
        let mut legacy = serde_json::to_value(&store).unwrap();
        legacy.as_object_mut().unwrap().remove("next_launch_serial");
        legacy["slots"]["0"]["relay"]
            .as_object_mut()
            .unwrap()
            .remove("launch_serial");
        let legacy: Store = serde_json::from_value(legacy).unwrap();
        validate(&legacy, "owner", 2).unwrap();
        assert_eq!(legacy.slots[&0].relay.as_ref().unwrap().launch_serial, 0);
        store.next_launch_serial = 6;
        assert!(validate(&store, "owner", 2).is_err());
        store.next_launch_serial = 7;
        let mut other = store.slots[&0].clone();
        other.reservation = "f".repeat(32);
        other.service = "other".into();
        store.slots.insert(1, other);
        assert!(validate(&store, "owner", 2).is_err());
        store.slots.clear();
        let decoded: Store = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
        validate(&decoded, "owner", 2).unwrap();
        assert_eq!(decoded.next_launch_serial, 7);
        store.next_launch_serial = u64::MAX;
        assert!(validate(&store, "owner", 2).is_err());
    }
    #[test]
    fn relay_phases_require_complete_bounded_identity() {
        let mut store = fixture();
        let relay = relay::Relay {
            transport: relay::Transport::Raw,
            launch_serial: 0,
            binary_sha256: "f".repeat(64),
            target_pid: 42,
            target_start: 123,
            port: 3000,
        };
        store.slots.get_mut(&0).unwrap().relay = Some(relay.clone());
        assert!(validate(&store, "owner", 1).is_err());
        for phase in ["starting", "running", "stopping", "stopped"] {
            store.slots.get_mut(&0).unwrap().phase = phase.into();
            validate(&store, "owner", 1).unwrap();
        }
        for case in 0..5 {
            let mut broken = relay.clone();
            match case {
                0 => broken.target_pid = 1,
                1 => broken.target_start = 0,
                2 => broken.target_start = u64::MAX,
                3 => broken.port = 0,
                _ => broken.binary_sha256 = "bad".into(),
            }
            store.slots.get_mut(&0).unwrap().relay = Some(broken);
            assert!(validate(&store, "owner", 1).is_err());
        }
        store.slots.get_mut(&0).unwrap().relay = None;
        assert!(validate(&store, "owner", 1).is_err());
    }
    #[test]
    fn assignments_require_ownership_capacity_unique_identity_and_reserved_phase() {
        validate(&fixture(), "owner", 1).unwrap();
        assert!(validate(&fixture(), "foreign", 1).is_err());
        assert!(validate(&fixture(), "owner", 0).is_err());
        for case in 0..6 {
            let mut store = fixture();
            match case {
                0 => store.slots.get_mut(&0).unwrap().phase = "running".into(),
                1 => store.slots.get_mut(&0).unwrap().generation = "bad".into(),
                2 => store.slots.get_mut(&0).unwrap().boot_id = "bad".into(),
                3 => {
                    let a = store.slots[&0].clone();
                    store.slots.insert(1, a);
                }
                4 => store.slots.get_mut(&0).unwrap().container_id = "bad".into(),
                _ => store.version = 2,
            }
            assert!(validate(&store, "owner", 2).is_err());
        }
    }
    #[test]
    fn declared_route_publication_requires_complete_normalized_names_and_unix() {
        let route = crate::project::RoutingPlan {
            project_host: None,
            hostnames: vec![
                "search.example.hack".into(),
                "search.example.localhost".into(),
            ],
            port: 6980,
        };
        let exact = vec![
            "Search.Example.Localhost.".into(),
            "search.example.hack".into(),
        ];
        validate_route_publication(Some(&route), 6980, None, &exact).unwrap();
        for (upstream, host_port, names) in [
            (6981, None, exact.clone()),
            (6980, Some(8443), exact.clone()),
            (6980, None, vec![]),
            (6980, None, vec!["search.example.hack".into()]),
            (
                6980,
                None,
                vec![
                    "wrong.example.hack".into(),
                    "search.example.localhost".into(),
                ],
            ),
            (
                6980,
                None,
                vec![
                    "search.example.hack".into(),
                    "Search.Example.Hack.".into(),
                    "search.example.localhost".into(),
                ],
            ),
            (
                6980,
                None,
                vec![
                    "https://search.example.hack".into(),
                    "search.example.localhost".into(),
                ],
            ),
        ] {
            assert_eq!(
                validate_route_publication(Some(&route), upstream, host_port, &names)
                    .unwrap_err()
                    .code,
                "graph_route_publication"
            );
        }
        assert_eq!(
            route.hostnames,
            ["search.example.hack", "search.example.localhost"]
        );
    }

    #[test]
    fn legacy_publication_remains_subject_to_existing_publication_validation() {
        validate_route_publication(None, 3000, Some(8080), &[]).unwrap();
        validate_route_publication(None, 3000, None, &["legacy.example".into()]).unwrap();
    }
}

#[cfg(test)]
mod parallel_target_tests {
    use super::*;
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;

    const OWNER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const RUN: &str = "ffffffffffffffffffffffffffffffff";
    const BOOT: &str = "12345678-1234-1234-1234-123456789abc";
    const NETWORK: &str = "1111111111111111111111111111111111111111111111111111111111111111";

    fn hex_id(seed: u8) -> String {
        format!("{seed:02x}").repeat(32)
    }

    fn hex_token(seed: u8) -> String {
        format!("{seed:02x}").repeat(16)
    }

    fn write_receipt_fixture(receipt: &Receipt) -> (super::super::tests::Fixture, Candidate) {
        let fixture = super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&fixture.0).unwrap();
        let run_dir = directory(&candidate, &receipt.run).unwrap();
        state::private_directory(run_dir.parent().unwrap()).unwrap();
        state::private_directory(&run_dir).unwrap();
        state::write(&run_dir.join("state.json"), receipt).unwrap();
        (fixture, candidate)
    }

    fn build_receipt(services: &[(&str, bool, Option<u16>)]) -> Receipt {
        let image = format!("sha256:{}", "3".repeat(64));
        let mut resources = serde_json::Map::new();
        resources.insert(
            "network:default".into(),
            json!({
                "kind": "network",
                "key": "default",
                "name": format!("hkg-{RUN}-network-0"),
                "id": NETWORK,
                "phase": "created"
            }),
        );
        let mut readiness = serde_json::Map::new();
        let mut probes = serde_json::Map::new();
        for (idx, &(name, probed, loopback_port)) in services.iter().enumerate() {
            let cid = hex_id(0x20 + idx as u8);
            let mut res = json!({
                "kind": "container",
                "key": name,
                "name": format!("hkg-{RUN}-container-{idx}"),
                "id": cid,
                "image": image,
                "phase": "started"
            });
            if probed {
                res["routing"] = json!({
                    "hostnames": [format!("{name}.example.test")],
                    "port": 8080 + idx as u16
                });
                probes.insert(
                    name.into(),
                    json!({
                        "config": {
                            "port": 8080 + idx as u16,
                            "path": "/health",
                            "interval_ms": 5000,
                            "timeout_ms": 1000,
                            "retries": 3,
                            "start_period_ms": 0
                        },
                        "allocation": hex_token(0x40 + idx as u8),
                        "generation": hex_token(0x60 + idx as u8),
                        "binary": format!("/storage/hack-native-http-probe/{}", "f".repeat(64)),
                        "uid": 1000,
                        "gid": 1000,
                        "exec_id": hex_id(0x80 + idx as u8),
                        "started_ms": 1,
                        "phase": "running",
                        "start_interval_argv": true
                    }),
                );
            }
            if let Some(host_port) = loopback_port {
                res["loopback_ports"] = json!([{"host_port": host_port, "target": 3000}]);
            }
            resources.insert(format!("container:{name}"), res);
            readiness.insert(name.into(), json!("started"));
        }
        serde_json::from_value(json!({
            "version": 1,
            "run": RUN,
            "owner": OWNER,
            "namespace": "c".repeat(64),
            "plan_id": "d".repeat(64),
            "phase": "ready-observed",
            "readiness": readiness,
            "resources": resources,
            "probes": probes
        }))
        .unwrap()
    }

    struct SyncTargetInspection {
        receipt: Receipt,
        barrier: Option<Barrier>,
        delay: Option<Duration>,
        in_flight: AtomicUsize,
        peak: AtomicUsize,
        fail_network: Option<(&'static str, &'static str)>,
        fail_services: BTreeMap<String, (&'static str, &'static str)>,
        exited_services: BTreeSet<String>,
        foreign_exec_services: BTreeSet<String>,
        fail_probe_status_services: BTreeSet<String>,
    }

    impl SyncTargetInspection {
        fn new(receipt: Receipt) -> Self {
            Self {
                receipt,
                barrier: None,
                delay: None,
                in_flight: AtomicUsize::new(0),
                peak: AtomicUsize::new(0),
                fail_network: None,
                fail_services: BTreeMap::new(),
                exited_services: BTreeSet::new(),
                foreign_exec_services: BTreeSet::new(),
                fail_probe_status_services: BTreeSet::new(),
            }
        }

        fn enter(&self) {
            let current = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(current, Ordering::SeqCst);
            if let Some(barrier) = &self.barrier {
                barrier.wait();
            }
            if let Some(delay) = self.delay {
                std::thread::sleep(delay);
            }
        }

        fn leave(&self) {
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl Inspection for SyncTargetInspection {
        fn incarnation(&self) -> &str {
            OWNER
        }
        fn boot_id(&self) -> Result<&str, CandidateError> {
            Ok(BOOT)
        }
        fn verify(&self) -> Result<(), CandidateError> {
            Ok(())
        }
        fn get(&self, path: &str) -> Result<Value, CandidateError> {
            self.enter();
            let result: Result<Value, CandidateError> = (|| {
                let network = &self.receipt.resources["network:default"];
                if path == format!("/v1.53/networks/{NETWORK}") {
                    if let Some((code, msg)) = self.fail_network {
                        return Err(error(code, msg));
                    }
                    let mut containers = serde_json::Map::new();
                    for (idx, resource) in self
                        .receipt
                        .resources
                        .values()
                        .filter(|r| r.kind == Kind::Container)
                        .enumerate()
                    {
                        let cid = resource.id.as_ref().unwrap();
                        containers.insert(
                            cid.clone(),
                            json!({
                                "EndpointID": hex_id(0xa0 + idx as u8),
                                "IPv4Address": format!("172.18.0.{}/16", 2 + idx)
                            }),
                        );
                    }
                    return Ok(json!({
                        "Id": NETWORK,
                        "Name": network.name,
                        "Driver": "bridge",
                        "Internal": true,
                        "Labels": expected_labels(&self.receipt, network),
                        "Containers": containers
                    }));
                }
                for (name, probe) in &self.receipt.probes {
                    if path == format!("/v1.53/exec/{}/json", probe.exec_id.as_ref().unwrap()) {
                        let cid = if self.foreign_exec_services.contains(name) {
                            "9".repeat(64)
                        } else {
                            self.receipt.resources[&format!("container:{name}")]
                                .id
                                .clone()
                                .unwrap()
                        };
                        return Ok(json!({
                            "ContainerID": cid,
                            "Running": true,
                            "ProcessConfig": {
                                "entrypoint": "/run/hack-http-probe",
                                "arguments": probe.launch_arguments()?
                            }
                        }));
                    }
                }
                for (idx, resource) in self
                    .receipt
                    .resources
                    .values()
                    .filter(|r| r.kind == Kind::Container)
                    .enumerate()
                {
                    let cid = resource.id.as_ref().unwrap();
                    if path == format!("/v1.53/containers/{cid}/json") {
                        if let Some(&(code, msg)) = self.fail_services.get(&resource.key) {
                            return Err(error(code, msg));
                        }
                        let running = !self.exited_services.contains(&resource.key);
                        let state = if running {
                            json!({
                                "Status": "running",
                                "Running": true,
                                "Restarting": false,
                                "Pid": 200 + idx as u32,
                                "StartedAt": "2026-11-20T00:00:00Z"
                            })
                        } else {
                            json!({
                                "Status": "exited",
                                "Running": false,
                                "Restarting": false,
                                "ExitCode": 0,
                                "Pid": 0,
                                "StartedAt": "2026-11-20T00:00:00Z"
                            })
                        };
                        return Ok(json!({
                            "Id": cid,
                            "Name": format!("/{}", resource.name),
                            "Image": resource.image,
                            "Config": {"Labels": expected_labels(&self.receipt, resource)},
                            "State": state,
                            "HostConfig": {"NetworkMode": network.name},
                            "NetworkSettings": {
                                "Networks": {
                                    network.name.clone(): {
                                        "NetworkID": NETWORK,
                                        "EndpointID": hex_id(0xa0 + idx as u8),
                                        "IPAddress": format!("172.18.0.{}", 2 + idx)
                                    }
                                }
                            }
                        }));
                    }
                }
                panic!("unexpected path {path}");
            })();
            self.leave();
            result
        }
        fn probe_status(&self, id: &str) -> Result<Option<String>, CandidateError> {
            self.enter();
            let result = (|| {
                let resource = self
                    .receipt
                    .resources
                    .values()
                    .find(|r| r.kind == Kind::Container && r.id.as_deref() == Some(id))
                    .expect("known container id");
                if self.fail_probe_status_services.contains(&resource.key) {
                    return Err(error(
                        "probe_status_failed",
                        "synthetic probe archive error",
                    ));
                }
                let generation = &self.receipt.probes[&resource.key].generation;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis();
                Ok(Some(format!("v1 {generation} 5 1 0 {now} 2\n")))
            })();
            self.leave();
            result
        }
    }

    #[test]
    fn parallel_target_inspection_overlaps_network_container_and_probe_reads_and_matches_serial() {
        let receipt = build_receipt(&[("api", true, Some(8787)), ("web", true, None)]);
        let (_fixture, candidate) = write_receipt_fixture(&receipt);
        let services = BTreeSet::from(["api", "web"]);

        // 1 network + 2 * (container + exec + probe_status) = 7 concurrent tasks.
        let mut parallel_engine = SyncTargetInspection::new(receipt.clone());
        parallel_engine.barrier = Some(Barrier::new(7));
        let serial_engine = SyncTargetInspection::new(receipt);

        let parallel = inspect_targets_scoped_parallel(
            &candidate,
            &parallel_engine,
            RUN,
            &services,
            None,
            true,
        )
        .unwrap();
        let serial = inspect_targets_scoped_parallel(
            &candidate,
            &serial_engine,
            RUN,
            &services,
            None,
            false,
        )
        .unwrap();

        assert_eq!(parallel_engine.peak.load(Ordering::SeqCst), 7);
        assert_eq!(
            serde_json::to_value(&parallel.endpoints).unwrap(),
            serde_json::to_value(&serial.endpoints).unwrap()
        );
        assert_eq!(
            serde_json::to_value(&parallel.port_endpoints).unwrap(),
            serde_json::to_value(&serial.port_endpoints).unwrap()
        );
        assert_eq!(parallel.pids, serial.pids);
        assert_eq!(parallel.pending_ports, serial.pending_ports);
        assert_eq!(parallel.endpoints.len(), 2);
        assert_eq!(parallel.port_endpoints.len(), 1);
        assert_eq!(parallel.pids.len(), 2);
    }

    #[test]
    fn parallel_target_inspection_bounds_concurrency_to_max_wave_concurrency() {
        // 1 network + 4 * (container + exec + probe_status) = 13 tasks (> MAX_WAVE_CONCURRENCY).
        let receipt = build_receipt(&[
            ("svc0", true, None),
            ("svc1", true, Some(8101)),
            ("svc2", true, None),
            ("svc3", true, Some(8103)),
        ]);
        let (_fixture, candidate) = write_receipt_fixture(&receipt);
        let services = BTreeSet::from(["svc0", "svc1", "svc2", "svc3"]);

        let mut parallel_engine = SyncTargetInspection::new(receipt.clone());
        parallel_engine.delay = Some(Duration::from_millis(10));
        let serial_engine = SyncTargetInspection::new(receipt);

        let parallel = inspect_targets_scoped_parallel(
            &candidate,
            &parallel_engine,
            RUN,
            &services,
            None,
            true,
        )
        .unwrap();
        let serial = inspect_targets_scoped_parallel(
            &candidate,
            &serial_engine,
            RUN,
            &services,
            None,
            false,
        )
        .unwrap();

        let peak = parallel_engine.peak.load(Ordering::SeqCst);
        assert!(
            (2..=crate::project::execution::MAX_WAVE_CONCURRENCY).contains(&peak),
            "expected peak concurrency in 2..={}, got {peak}",
            crate::project::execution::MAX_WAVE_CONCURRENCY
        );
        assert_eq!(
            serde_json::to_value(&parallel.endpoints).unwrap(),
            serde_json::to_value(&serial.endpoints).unwrap()
        );
        assert_eq!(
            serde_json::to_value(&parallel.port_endpoints).unwrap(),
            serde_json::to_value(&serial.port_endpoints).unwrap()
        );
        assert_eq!(parallel.pids, serial.pids);
        assert_eq!(parallel.endpoints.len(), 4);
        assert_eq!(parallel.port_endpoints.len(), 2);
    }

    #[test]
    fn parallel_target_inspection_preserves_fail_closed_error_precedence() {
        let receipt = build_receipt(&[("api", true, None), ("web", true, None)]);
        let (_fixture, candidate) = write_receipt_fixture(&receipt);
        let services = BTreeSet::from(["api", "web"]);

        // 1. Network error takes precedence over container errors.
        let mut engine = SyncTargetInspection::new(receipt.clone());
        engine.fail_network = Some(("network_err", "network failed"));
        engine
            .fail_services
            .insert("api".into(), ("api_err", "api failed"));
        let err = inspect_targets_scoped_parallel(&candidate, &engine, RUN, &services, None, true)
            .err()
            .expect("expected network error");
        assert_eq!(err.code, "network_err");

        // 2. Deterministic service order: "api" error precedes "web" error.
        let mut engine = SyncTargetInspection::new(receipt.clone());
        engine
            .fail_services
            .insert("api".into(), ("api_err", "api failed"));
        engine
            .fail_services
            .insert("web".into(), ("web_err", "web failed"));
        let err = inspect_targets_scoped_parallel(&candidate, &engine, RUN, &services, None, true)
            .err()
            .expect("expected api error");
        assert_eq!(err.code, "api_err");

        // 3. Foreign probe exec identity fails closed even when sample is healthy.
        let mut engine = SyncTargetInspection::new(receipt.clone());
        engine.foreign_exec_services.insert("web".into());
        let err = inspect_targets_scoped_parallel(&candidate, &engine, RUN, &services, None, true)
            .err()
            .expect("expected probe identity error");
        assert_eq!(err.code, "graph_probe_identity");

        // 4. Exited container ignores prefetched probe status errors and is omitted cleanly.
        let mut engine = SyncTargetInspection::new(receipt);
        engine.exited_services.insert("web".into());
        engine.fail_probe_status_services.insert("web".into());
        let targets =
            inspect_targets_scoped_parallel(&candidate, &engine, RUN, &services, None, true)
                .unwrap();
        assert!(targets.endpoints.contains_key("api"));
        assert!(!targets.endpoints.contains_key("web"));
        assert!(!targets.pids.contains_key("web"));
    }

    #[test]
    fn admitted_publication_revalidation_skips_second_relay_inspect_but_keeps_store_and_target_fences()
     {
        use std::cell::Cell;

        let receipt = build_receipt(&[("web", true, None)]);
        let (_fixture, candidate) = write_receipt_fixture(&receipt);
        let reservation = "e".repeat(32);
        let make_targets = |exited: bool| {
            let mut engine = SyncTargetInspection::new(receipt.clone());
            if exited {
                engine.exited_services.insert("web".into());
            }
            inspect_targets_scoped_parallel(
                &candidate,
                &engine,
                RUN,
                &BTreeSet::from(["web"]),
                None,
                false,
            )
            .unwrap()
        };
        let baseline_targets = make_targets(false);
        let endpoint = &baseline_targets.endpoints["web"];
        let make_assignment = |phase: &str| Assignment {
            reservation: reservation.clone(),
            run: RUN.into(),
            service: "web".into(),
            generation: endpoint.generation.clone(),
            container_id: endpoint.container_id.clone(),
            network_id: endpoint.network_id.clone(),
            boot_id: BOOT.into(),
            phase: phase.into(),
            loopback_port: None,
            relay: Some(relay::Relay {
                transport: relay::Transport::ReservationV1,
                launch_serial: 1,
                binary_sha256: "9".repeat(64),
                target_pid: 200,
                target_start: 100,
                port: 8080,
            }),
        };
        let mut store = Store {
            version: 1,
            owner: OWNER.into(),
            next_launch_serial: 2,
            slots: BTreeMap::from([(0, make_assignment("running"))]),
        };

        // 1. Admitted fast path (`recheck_guest_relay = false`) skips relay inspect
        //    when store + live target + boot_id match.
        let relay_calls = Cell::new(0usize);
        let targets_ok = make_targets(false);
        verify_publication_upstream_revalidation(
            &store,
            RUN,
            0,
            &reservation,
            BOOT,
            false,
            |_| Ok(targets_ok),
            |_| {
                relay_calls.set(relay_calls.get() + 1);
                Ok("running".into())
            },
        )
        .unwrap();
        assert_eq!(relay_calls.get(), 0);

        // 2. Standalone path (`recheck_guest_relay = true`) still calls relay inspect
        //    and refuses a non-running relay.
        let targets_ok = make_targets(false);
        let err = verify_publication_upstream_revalidation(
            &store,
            RUN,
            0,
            &reservation,
            BOOT,
            true,
            |_| Ok(targets_ok),
            |_| {
                relay_calls.set(relay_calls.get() + 1);
                Ok("stopped".into())
            },
        )
        .err()
        .expect("stopped relay must fail standalone revalidation");
        assert_eq!(err.code, "bridge_assignment");
        assert_eq!(relay_calls.get(), 1);

        // 3. Admitted fast path still fails closed on live target loss (exited container)
        //    or boot_id drift.
        let targets_exited = make_targets(true);
        let err = verify_publication_upstream_revalidation(
            &store,
            RUN,
            0,
            &reservation,
            BOOT,
            false,
            |_| Ok(targets_exited),
            |_| panic!("relay inspect must not run"),
        )
        .err()
        .expect("exited container must fail admitted revalidation");
        assert_eq!(err.code, "bridge_assignment");

        let targets_ok = make_targets(false);
        let err = verify_publication_upstream_revalidation(
            &store,
            RUN,
            0,
            &reservation,
            "different-boot-id",
            false,
            |_| Ok(targets_ok),
            |_| panic!("relay inspect must not run"),
        )
        .err()
        .expect("drifted boot_id must fail");
        assert_eq!(err.code, "bridge_assignment");

        // 4. Admitted fast path still fails closed when store phase mutates away from running.
        store.slots.insert(0, make_assignment("stopping"));
        let targets_ok = make_targets(false);
        let err = verify_publication_upstream_revalidation(
            &store,
            RUN,
            0,
            &reservation,
            BOOT,
            false,
            |_| Ok(targets_ok),
            |_| panic!("relay inspect must not run"),
        )
        .err()
        .expect("mutated store phase must fail");
        assert_eq!(err.code, "bridge_assignment");
    }
}

#[cfg(test)]
#[path = "bridges/batch_tests.rs"]
mod batch_tests;
