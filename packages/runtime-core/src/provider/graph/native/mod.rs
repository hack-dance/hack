//! Native authored lowering; runtime ownership and effects are separately admitted.
use super::*;

mod archive;
use crate::{project::native::NativeInputs, provider::native_input};
pub(super) use archive::has_history;
pub mod endpoints;
#[cfg(target_os = "macos")]
pub mod foreground;
mod journal;
#[cfg(target_os = "macos")]
mod log_follow;
pub mod persistent_data;
mod runtime;
#[cfg(target_os = "macos")]
pub(super) use log_follow::follow_logs;
pub(super) mod routes;
pub mod selection;
mod source;
pub use journal::{BootCheck, Phase, Receipt, boot_check};
pub use persistent_data::engine::StorageTool;
pub(super) use runtime::reservations;
pub(super) use runtime::reservations_except;
pub use runtime::run_with_storage_tool;
pub use runtime::{Snapshot, cleanup, inspect, run};
#[cfg(target_os = "macos")]
pub(super) use runtime::{recorded, verify_removed_ended_boot};

/// Bind an observed Unix publication to the service in its current ready
/// journal. This is a local read, without engine inspection or a new lease.
pub(super) fn published_resource(
    candidate: &Candidate,
    owner: &str,
    boot: &str,
    run: &str,
    service: &str,
) -> Option<Resource> {
    let (mut receipt, _) = journal::load(candidate, run, owner, boot).ok()?;
    if receipt.phase != Phase::ReadyObserved {
        return None;
    }
    let mut resource = receipt.resources.remove(&format!("container:{service}"))?;
    // Native authored sites are always project origins, never service
    // subdomains. The optional OAuth host cannot define a local name.
    let route = resource.routing.as_mut()?;
    route.project_host = route
        .hostnames
        .iter()
        .find(|host| crate::project::localhost::alias(service, host).is_some())
        .cloned();
    Some(resource)
}

/// True only when this pool owner's run has fully retired: its journal passes the
/// strict same-owner read, no staging file or data-tool intent remains, and its phase
/// is `Removed`, which already requires every owned resource to be removed. Such a run
/// no longer uses the project share its source binding names. Any other state,
/// including an unreadable or foreign journal, is not retired.
pub(in crate::provider) fn retired(
    candidate: &Candidate,
    run: &str,
    owner: &str,
) -> Result<bool, CandidateError> {
    let (receipt, root) = journal::load_owned(candidate, run, owner)?;
    persistent_data::tool::require_idle(&root)?;
    Ok(receipt.phase == Phase::Removed)
}

/// Re-read the exact terminal journal before an authored frontend removes
/// its start and Ready records. A child reply alone cannot authorize removal.
pub fn confirm_removal(
    candidate: &Candidate,
    review: &native_input::Review,
    ready: Option<&Receipt>,
    reported: &Receipt,
) -> Result<(), CandidateError> {
    let scope = review.scope();
    review.validate(scope)?;
    if reported.review() != review || reported.phase() != &Phase::Removed {
        return Err(refused());
    }
    reported.validate(scope.run, reported.owner())?;
    if let Some(saved) = ready {
        saved.ready_run(scope.namespace)?;
        reported.check_binding(saved)?;
    }
    let (actual, root) = journal::load_owned(candidate, scope.run, reported.owner())?;
    persistent_data::tool::require_idle(&root)?;
    if actual.phase() != &Phase::Removed {
        return Err(refused());
    }
    actual.check_binding(reported)
}

pub(in crate::provider) fn environment_binding(
    candidate: &Candidate,
    owner: &str,
    boot: &str,
    binding: &crate::provider::native_environment::Binding,
    service: &str,
    staging: bool,
) -> Result<(), CandidateError> {
    let (receipt, _) = journal::load(candidate, &binding.run, owner, boot)?;
    let resource = receipt
        .resources
        .get(&format!("container:{service}"))
        .ok_or_else(refused)?;
    let scope = receipt.review.scope();
    if binding.namespace != scope.namespace
        || binding.review != receipt.review.review_id()
        || binding.container != resource.name
        || (staging
            && (receipt.phase != Phase::Preparing
                || resource.phase != "create-intent"
                || resource.id.is_some()))
        || (!staging && resource.phase == "reserved")
    {
        return Err(refused());
    }
    Ok(())
}

/// Public engine configuration only, deliberately without Debug/Serialize.
/// No image inspection, private staging, journal or engine effect is performed here.
pub struct Configuration {
    graph: execution::Graph,
    review: native_input::Review,
    configs: BTreeMap<String, Value>,
    resources: BTreeMap<String, Resource>,
    topology: Option<crate::project::native::NetworkTopology>,
    source: Option<source::Binding>,
    storage: BTreeSet<String>,
    data_mounts: BTreeMap<String, Vec<crate::project::native::StorageMount>>,
    data: BTreeMap<String, persistent_data::engine::Reference>,
}
impl Configuration {
    pub fn graph(&self) -> &execution::Graph {
        &self.graph
    }
    pub fn review(&self) -> &native_input::Review {
        &self.review
    }
    pub fn containers(&self) -> &BTreeMap<String, Value> {
        &self.configs
    }
    pub fn resources(&self) -> &BTreeMap<String, Resource> {
        &self.resources
    }
}

fn refused() -> CandidateError {
    error(
        "native_graph_admission",
        "Native consumption requires its exact compiler review, immutable images, bounded process/readiness and a separately admitted live-source or persistent-storage contract; values omitted.",
    )
}

fn labels(owner: &str, review: &native_input::Review, resource: &Resource) -> Value {
    let scope = review.scope();
    json!({
        "io.hack-local.owner":owner,"io.hack-local.graph":scope.run,
        "io.hack-local.namespace":scope.namespace,"io.hack-local.plan":review.review_id(),
        "io.hack-local.kind":resource.kind.word(),"io.hack-local.resource":resource.key,
        "io.hack-local.input-kind":"native"
    })
}

/// Lower only freshly prepared native compiler input, without constructing Compose PlanData.
/// Owner shape is checked here; the execution consumer must verify the real guest,
/// authored selection, images and combined reservations before any create.
pub fn configuration(
    prepared: &native_input::Prepared,
    owner: &str,
) -> Result<Configuration, CandidateError> {
    configuration_with_source(prepared, owner, None)
}
fn configuration_with_source(
    prepared: &native_input::Prepared,
    owner: &str,
    source: Option<source::Binding>,
) -> Result<Configuration, CandidateError> {
    prepared.remaining()?;
    let inputs: &NativeInputs = prepared.inputs();
    let review = prepared.review();
    review.validate(review.scope())?;
    if !hex(owner, 32)
        || inputs.review_identity() != *review.compiler_identity()
        || !inputs.managed_environment.is_empty()
        || inputs.source.root != "."
        || inputs.workloads.len() != inputs.graph.services.len()
        || inputs.workloads.keys().ne(inputs.graph.services.keys())
        || inputs.route.as_ref().is_some_and(|route| {
            !super::routes::valid_intent(&route.routing)
                || inputs.workloads.get(&route.service).is_none_or(|workload| {
                    !matches!(workload.kind, hack_config_compiler::WorkloadKind::Service)
                })
        })
    {
        return Err(refused());
    }
    let mounts: BTreeMap<_, _> = inputs
        .workloads
        .iter()
        .filter_map(|(name, workload)| {
            workload
                .source_mount
                .as_ref()
                .map(|mount| (name.clone(), mount.clone()))
        })
        .collect();
    if source.is_some() && !inputs.storage.is_empty() {
        return Err(refused());
    }
    match (&source, mounts.is_empty()) {
        (None, true) => {}
        (Some(source), false) if source.mounts == mounts => source.validate(
            &inputs
                .graph
                .services
                .iter()
                .map(|(name, service)| (name.clone(), service.ready))
                .collect(),
        )?,
        _ => return Err(refused()),
    }
    let mut configs = BTreeMap::new();
    let mut resources = BTreeMap::new();
    let policies = inputs.topology.as_ref().map_or_else(
        || BTreeMap::from([("default".to_owned(), false)]),
        |topology| topology.networks.clone(),
    );
    let mut network_names = BTreeMap::new();
    for (index, (key, internal)) in policies.iter().enumerate() {
        let network = Resource {
            routing: None,
            networks: None,
            outbound: !internal,
            cache: None,
            cache_provenance: None,
            disposable_caches: Vec::new(),
            loopback_ports: Vec::new(),
            restart_policy: None,
            kind: Kind::Network,
            key: key.clone(),
            name: format!("hkn-{}-network-{index}", review.scope().run),
            id: None,
            cleanup_observed_create: false,
            image: None,
            phase: "reserved".into(),
            amd64_emulation: None,
        };
        network_names.insert(key.clone(), network.name.clone());
        resources.insert(format!("network:{key}"), network);
    }
    for (index, (name, workload)) in inputs.workloads.iter().enumerate() {
        if !image_id(&workload.image) {
            return Err(refused());
        }
        let attachments = inputs.topology.as_ref().map_or_else(
            || BTreeMap::from([("default".to_owned(), Vec::new())]),
            |topology| topology.attachments.get(name).cloned().unwrap_or_default(),
        );
        if attachments.is_empty() || attachments.keys().any(|key| !policies.contains_key(key)) {
            return Err(refused());
        }
        let resource = Resource {
            // Present only for a publishing owner's admitted route.
            routing: inputs
                .route
                .as_ref()
                .filter(|route| route.service == *name)
                .map(|route| route.routing.clone()),
            networks: Some(attachments.keys().cloned().collect()),
            outbound: false,
            cache: None,
            cache_provenance: None,
            disposable_caches: Vec::new(),
            loopback_ports: Vec::new(),
            restart_policy: None,
            kind: Kind::Container,
            key: name.clone(),
            name: format!("hkn-{}-container-{index}", review.scope().run),
            id: None,
            cleanup_observed_create: false,
            image: Some(workload.image.clone()),
            phase: "reserved".into(),
            amd64_emulation: None,
        };
        let mut config = config::container_base(&workload.image, labels(owner, review, &resource));
        if workload.source_mount.is_some() {
            config["HostConfig"]["Mounts"] =
                json!([source.as_ref().ok_or_else(refused)?.config(name)?]);
        }
        let (primary, mut endpoints) = config::network_config(
            name,
            resource.networks.as_ref().ok_or_else(refused)?,
            &network_names,
        )?;
        for (logical, aliases) in &attachments {
            let physical = network_names.get(logical).ok_or_else(refused)?;
            let entry = endpoints.get_mut(physical).ok_or_else(refused)?;
            entry["Aliases"] = json!(
                std::iter::once(name.clone())
                    .chain(aliases.iter().cloned())
                    .collect::<Vec<_>>()
            );
        }
        config["HostConfig"]["NetworkMode"] = json!(primary);
        config["NetworkingConfig"] = json!({"EndpointsConfig":endpoints});
        for (field, value) in [
            ("Cmd", workload.command.as_ref()),
            ("Entrypoint", workload.entrypoint.as_ref()),
        ] {
            if let Some(value) = value {
                config[field] = json!(value);
            }
        }
        if let Some(init) = workload.init {
            config["HostConfig"]["Init"] = json!(init);
        }
        if let Some(directory) = &workload.working_directory {
            config["WorkingDir"] = json!(directory);
        }
        if !workload.environment.is_empty() {
            config["Env"] = json!(
                workload
                    .environment
                    .iter()
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect::<Vec<_>>()
            );
        }
        if let Some(shutdown) = &workload.shutdown {
            if let Some(signal) = &shutdown.signal {
                config["StopSignal"] = json!(signal);
            }
            if let Some(ms) = shutdown.grace_ms {
                // Docker's create StopTimeout has whole-second precision. Do not
                // silently round authored milliseconds before timing is qualified.
                if ms % 1000 != 0 || ms > 30_000 {
                    return Err(refused());
                }
                config["StopTimeout"] = json!(ms / 1000);
            }
        }
        if let Some(readiness) = &workload.readiness {
            // The authored readiness schema has no startup cadence: every check gets the fast
            // first check (HACK-2443).
            config["Healthcheck"] = json!({
                "Test":readiness.test,"Interval":u64::from(readiness.interval_ms)*1_000_000,
                "Timeout":u64::from(readiness.timeout_ms)*1_000_000,"Retries":readiness.retries,
                "StartPeriod":crate::project::DEFAULT_START_PERIOD_NANOS,
                "StartInterval":crate::project::DEFAULT_START_INTERVAL_NANOS
            });
        }
        resources.insert(format!("container:{name}"), resource);
        configs.insert(name.clone(), config);
    }
    prepared.remaining()?;
    Ok(Configuration {
        graph: inputs.graph.clone(),
        review: review.clone(),
        configs,
        resources,
        topology: inputs.topology.clone(),
        source,
        storage: inputs.storage.clone(),
        data_mounts: inputs
            .workloads
            .iter()
            .filter(|(_, workload)| !workload.mounts.is_empty())
            .map(|(name, workload)| (name.clone(), workload.mounts.clone()))
            .collect(),
        data: BTreeMap::new(),
    })
}

#[cfg(test)]
pub(crate) mod publication_wait;
#[cfg(test)]
mod tests;
