use super::*;
use crate::project::{execution::Graph, inputs::ExecutionInputs};
use crate::provider::image_platform::ImagePlatform;
use std::collections::BTreeSet;

/// Common bounded container isolation. Input-family lowering owns all overrides;
/// this does not select an image, grant ownership or authorize engine effects.
/// Every capability is dropped here; only Compose-file lowering adds the explicit
/// Docker default profile (`project::capabilities`). Authored native services and
/// their persistent-data policy keep this empty set.
pub(super) fn container_base(image: &str, labels: Value) -> Value {
    json!({"Image":image,"Labels":labels,"HostConfig":{
        "NetworkMode":"none","Memory":0,"NanoCpus":0,
        "ReadonlyRootfs":false,"CapDrop":["ALL"],"SecurityOpt":["no-new-privileges"],"Init":false,
        "Mounts":[],"ShmSize":67108864,
        "RestartPolicy":{"Name":"no"},"LogConfig":{"Type":"json-file","Config":{"max-size":"1m","max-file":"1"}}
    }})
}

pub(super) struct Prepared {
    pub graph: Graph,
    pub cache_initializers: BTreeMap<String, String>,
    /// Earlier whole-document identities of this review's cache volumes, keyed by
    /// logical volume. Only [`retain_recorded_legacy_caches`] may select one.
    pub legacy_caches: BTreeMap<String, dependency_cache::CacheBinding>,
    pub configs: BTreeMap<String, Value>,
    /// Services with an injected start interval, and whether the period was also injected.
    pub default_health_cadence: BTreeMap<String, DefaultHealthCadence>,
    pub probes: BTreeMap<String, super::super::http_probe::HttpProbe>,
    pub resources: BTreeMap<String, Resource>,
    pub namespace: String,
    pub plan_id: String,
}
/// A receipt recorded before cache identities bound only the initializer's own
/// definition keeps its exact cache volume while the review still resolves to
/// that recorded identity under the earlier formula. Nothing else is projected:
/// a changed input yields a different legacy identity and the current one stays.
pub(super) fn retain_recorded_legacy_caches(prepared: &mut Prepared, receipt: &Receipt) {
    let mut renamed = BTreeMap::new();
    for (volume, legacy) in &prepared.legacy_caches {
        let key = format!("volume:{volume}");
        let Some(resource) = prepared.resources.get_mut(&key) else {
            continue;
        };
        if resource.cache.as_ref() == Some(legacy)
            || receipt
                .resources
                .get(&key)
                .and_then(|old| old.cache.as_ref())
                != Some(legacy)
        {
            continue;
        }
        renamed.insert(resource.name.clone(), legacy.name());
        resource.name = legacy.name();
        resource.cache = Some(legacy.clone());
    }
    if renamed.is_empty() {
        return;
    }
    for config in prepared.configs.values_mut() {
        if let Some(mounts) = config["HostConfig"]["Mounts"].as_array_mut() {
            for mount in mounts.iter_mut().filter(|m| m["Type"] == "volume") {
                if let Some(name) = mount["Source"].as_str().and_then(|s| renamed.get(s)) {
                    mount["Source"] = json!(name);
                }
            }
        }
    }
}

/// After source replay admission, preserve the original graph ownership identity
/// on restored requests. Never change resource names, images, routes or cache keys.
pub(super) fn retain_replay_ownership(
    prepared: &mut Prepared,
    receipt: &Receipt,
) -> Result<(), CandidateError> {
    retain_ownership(prepared, receipt, None)
}

pub(super) fn retain_hostname_change_ownership(
    prepared: &mut Prepared,
    receipt: &Receipt,
    change: &hostname_change::Verified,
) -> Result<(), CandidateError> {
    retain_ownership(prepared, receipt, Some(change))
}

fn retain_ownership(
    prepared: &mut Prepared,
    receipt: &Receipt,
    change: Option<&hostname_change::Verified>,
) -> Result<(), CandidateError> {
    retain_recorded_legacy_caches(prepared, receipt);
    let same = change.map_or_else(
        || same_resource_bindings(&prepared.resources, &receipt.resources),
        |change| change.matches_resources(&prepared.resources, receipt),
    );
    if prepared.namespace != receipt.namespace || !same {
        return Err(error(
            "graph_receipt",
            "Replay resources differ from their retained ownership.",
        ));
    }
    for (name, config) in &mut prepared.configs {
        let resource = prepared
            .resources
            .get(&format!("container:{name}"))
            .ok_or_else(|| error("graph_receipt", "Replay container identity is missing."))?;
        if config["Labels"]
            != labels(
                &receipt.owner,
                &receipt.run,
                &receipt.namespace,
                &prepared.plan_id,
                resource,
            )
        {
            return Err(error(
                "graph_receipt",
                "Replay generated labels differ from expected ownership.",
            ));
        }
        config["Labels"] = labels(
            &receipt.owner,
            &receipt.run,
            &receipt.namespace,
            &receipt.plan_id,
            resource,
        );
    }
    prepared.plan_id = receipt.plan_id.clone();
    Ok(())
}

fn unsupported() -> CandidateError {
    error(
        "graph_subset",
        "Graph driver requires pinned images, explicit managed environment delivery, internal networks and named volumes; build, unbound/writable source, port, router or ownership label and external logging overrides remain gated.",
    )
}
pub(super) fn prepare(
    inputs: ExecutionInputs,
    readiness: &BTreeMap<String, Condition>,
    run: &str,
    owner: &str,
    source: Option<&source::Inputs>,
) -> Result<Prepared, CandidateError> {
    prepare_delivery(
        inputs,
        readiness,
        run,
        owner,
        source,
        DeliveryOptions::default(),
    )
}
#[derive(Default)]
pub(super) struct DeliveryOptions {
    pub environment: bool,
    pub dependency_hosts: bool,
    pub routing_enrolled: bool,
    pub loopback_ports: bool,
}
/// Most loopback publications one graph may own. Each uses one application
/// bridge slot and one host listener, shared with route bridges.
pub(super) const MAX_LOOPBACK_PORTS: usize = 16;

fn port_refused(message: impl Into<crate::ErrorMessage>) -> CandidateError {
    error("graph_port_publication", message)
}

/// Default readiness for file review. Routing is assumed enrolled and every
/// declared dependency initializer admitted; the CLI separately checks those grants.
pub(crate) fn compose_start_readiness(plan: &project::PlanData) -> BTreeMap<String, Condition> {
    let mut goals = plan
        .services
        .iter()
        .filter(|(_, s)| s.active)
        .map(|(name, service)| {
            (
                name.clone(),
                if service.healthcheck.is_some() {
                    Condition::Healthy
                } else {
                    Condition::Started
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    for service in plan.services.values().filter(|s| s.active) {
        for (name, edge) in &service.dependencies {
            if goals.contains_key(name) {
                match edge.condition.as_str() {
                    "service_completed_successfully" => {
                        goals.insert(name.clone(), Condition::Completed);
                    }
                    "service_healthy" => {
                        goals.insert(name.clone(), Condition::Healthy);
                    }
                    _ => {}
                }
            }
        }
    }
    for (name, service) in plan.services.iter().filter(|(_, s)| s.active) {
        if service.one_shot || service.dependency_cache.is_some() {
            goals.insert(name.clone(), Condition::Completed);
        }
        if service.routing.is_some() {
            goals.insert(name.clone(), Condition::Healthy);
        }
    }
    goals
}

struct FileLocalAdmission {
    graph: Graph,
    networks: BTreeSet<String>,
    volumes: BTreeSet<String>,
    publications: BTreeMap<String, Vec<LoopbackPort>>,
    restart_policies: BTreeMap<String, super::restart_policy::RestartPolicy>,
    capabilities: BTreeMap<String, Vec<String>>,
}

struct FileLocalContext<'a> {
    plan: &'a project::PlanData,
    readiness: &'a BTreeMap<String, Condition>,
    managed_services: &'a BTreeSet<String>,
    host_services: &'a BTreeSet<String>,
    routing_enrolled: bool,
    loopback_ports: bool,
}

fn collect_admission<T>(
    errors: &mut Vec<CandidateError>,
    result: Result<T, CandidateError>,
) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            errors.push(error);
            None
        }
    }
}

/// The single assembly of file-local start checks. It performs no acquisition or
/// provider I/O. Start uses its admitted products or first refusal; review exposes
/// every refusal. Every active service's capabilities are present on success.
fn file_local_admission(
    context: FileLocalContext<'_>,
) -> Result<FileLocalAdmission, Vec<CandidateError>> {
    let FileLocalContext {
        plan,
        readiness,
        managed_services,
        host_services,
        routing_enrolled,
        loopback_ports,
    } = context;
    let mut errors = Vec::new();
    let graph = collect_admission(&mut errors, Graph::from_plan(plan, readiness));
    let mut capabilities = BTreeMap::new();
    let mut restart_policies = BTreeMap::new();
    if let Some(graph) = &graph {
        collect_admission(
            &mut errors,
            routes::validate_plan(plan, graph, routing_enrolled),
        );
        for (name, service) in plan.services.iter().filter(|(_, s)| s.active) {
            let ready = graph.services[name].ready;
            for result in [
                validate_readiness_role(service, ready),
                validate_probe(service, ready),
            ] {
                collect_admission(
                    &mut errors,
                    result.map_err(|error| error.with_service(name)),
                );
            }
            if let Some(effective) = collect_admission(
                &mut errors,
                project::capabilities::effective(service.capabilities.as_ref())
                    .map_err(|error| error.with_service(name)),
            ) {
                capabilities.insert(name.clone(), effective);
            }
            if let Some(cache) = &service.dependency_cache {
                if let Some(volume) = plan.volumes.get(&cache.volume) {
                    collect_admission(
                        &mut errors,
                        validate_disposable_cache(true, &volume.disposable_caches)
                            .map_err(|error| error.with_service(name)),
                    );
                }
            }
            if let Some(Some(policy)) = collect_admission(
                &mut errors,
                super::restart_policy::admit(&super::restart_policy::Admission {
                    service,
                    ready,
                    managed_environment: managed_services.contains(name),
                    host_dependencies: !service.extra_hosts.is_empty()
                        || host_services.contains(name),
                })
                .map_err(|error| error.with_service(name)),
            ) {
                restart_policies.insert(name.clone(), policy);
            }
        }
    }
    let publications = collect_admission(&mut errors, loopback_publications(plan, loopback_ports));
    let configuration = collect_admission(
        &mut errors,
        declared_configuration(plan, loopback_ports, routing_enrolled),
    );
    match (graph, publications, configuration) {
        (Some(graph), Some(publications), Some((networks, volumes))) if errors.is_empty() => {
            Ok(FileLocalAdmission {
                graph,
                networks,
                volumes,
                publications,
                restart_policies,
                capabilities,
            })
        }
        _ => Err(errors),
    }
}

/// Names-only review context changes findings, never plan or ownership identity.
pub(crate) fn compose_start_refusals(
    plan: &project::PlanData,
    readiness: &BTreeMap<String, Condition>,
    managed_services: &BTreeSet<String>,
) -> Vec<CandidateError> {
    file_local_admission(FileLocalContext {
        plan,
        readiness,
        managed_services,
        host_services: &BTreeSet::new(),
        routing_enrolled: true,
        loopback_ports: true,
    })
    .err()
    .unwrap_or_default()
}

fn validate_disposable_cache(shared: bool, directories: &[String]) -> Result<(), CandidateError> {
    if shared && !directories.is_empty() {
        return Err(error(
            "graph_disposable_cache",
            "A shared dependency cache volume cannot declare disposable cache directories.",
        ));
    }
    Ok(())
}

fn validate_readiness_role(
    service: &project::ServicePlan,
    ready: Condition,
) -> Result<(), CandidateError> {
    if service.dependency_cache.is_some() && ready != Condition::Completed {
        return Err(error(
            "graph_cache_readiness",
            "Dependency cache initializers require successful completion readiness.",
        ));
    }
    if service.one_shot && ready != Condition::Completed {
        return Err(error(
            "graph_one_shot_readiness",
            "One-shot services require successful completion readiness.",
        ));
    }
    Ok(())
}

fn validate_probe(service: &project::ServicePlan, ready: Condition) -> Result<(), CandidateError> {
    let Some(probe) = service
        .healthcheck
        .as_ref()
        .and_then(|h| h.native_http.as_ref())
    else {
        return Ok(());
    };
    if !cfg!(feature = "native-http-probe") {
        return Err(error(
            "native_http_unavailable",
            "Build the candidate with native-http-probe to run native HTTP checks.",
        ));
    }
    probe.validate()?;
    if ready == Condition::Completed {
        return Err(error(
            "native_http_readiness",
            "Native HTTP requires a long-running service readiness goal.",
        ));
    }
    if service.mounts.iter().any(|mount| {
        mount.target == "/"
            || mount.target == "/run"
            || mount.target.starts_with("/run/hack-http-probe")
    }) {
        return Err(error(
            "native_http_mount",
            "Mount overlaps a reserved HTTP probe path.",
        ));
    }
    Ok(())
}

/// Admit reviewed Compose `ports` of active services as owned host-loopback TCP
/// publications. Only the foreground owner, which starts and retires the host
/// publishers, admits them; every other path keeps refusing `ports` with
/// `graph_subset`. Review already narrowed all-interface bindings to loopback.
pub(super) fn loopback_publications(
    plan: &project::PlanData,
    enabled: bool,
) -> Result<BTreeMap<String, Vec<LoopbackPort>>, CandidateError> {
    let mut result = BTreeMap::new();
    if !enabled {
        return Ok(result);
    }
    let mut host_ports = BTreeSet::new();
    for (name, service) in plan.services.iter().filter(|(_, s)| s.active) {
        let mut ports = Vec::new();
        for port in &service.ports {
            if port.protocol != "tcp" {
                return Err(port_refused(
                    "Native publishes only TCP ports; keep UDP publication on the Compose backend.",
                )
                .with_service(name));
            }
            if port.proposed_host_ip != "127.0.0.1" {
                return Err(port_refused(
                    "Native publishes ports only on IPv4 loopback (127.0.0.1); IPv6 loopback publication is not available yet.",
                ).with_service(name));
            }
            let Some(host_port) = port.published else {
                return Err(port_refused(
                    "Native requires an explicit published host port; an engine-assigned host port is not modeled.",
                ).with_service(name));
            };
            if service.network_mode != "project-networks" || service.networks.is_empty() {
                return Err(port_refused(
                    "A published port requires a service attached to a project network.",
                )
                .with_service(name));
            }
            if !host_ports.insert(host_port) {
                return Err(
                    port_refused("Two active publications request the same host port.")
                        .with_service(name),
                );
            }
            ports.push(LoopbackPort {
                host_port,
                target: port.target,
            });
        }
        ports.sort();
        if !ports.is_empty() {
            result.insert(name.clone(), ports);
        }
    }
    if host_ports.len() > MAX_LOOPBACK_PORTS {
        return Err(port_refused(
            "At most 16 published ports fit one native graph.",
        ));
    }
    Ok(result)
}

/// File-local graph subset and reservation budgets. Image/source bindings are
/// checked separately, after acquisition; this helper performs no I/O.
fn declared_configuration(
    plan: &project::PlanData,
    loopback_ports: bool,
    routing_enrolled: bool,
) -> Result<(BTreeSet<String>, BTreeSet<String>), CandidateError> {
    if plan.services.values().filter(|s| s.active).count() > MAX_SERVICES {
        return Err(error(
            "graph_budget",
            "At most 32 services fit this driver profile; aggregate resource limits also apply.",
        ));
    }
    let mut networks = BTreeSet::new();
    let mut volumes = BTreeSet::new();
    let mut total_memory = 0u64;
    let mut total_cpus = 0f64;
    let mut findings = Vec::new();
    let mut first_error = None;
    for (name, service) in plan.services.iter().filter(|(_, s)| s.active) {
        let guest = host_guest();
        let mut refuse = |field, message, fix| {
            findings.push(
                crate::error::ConfigurationRefusal::new(field, message, fix).with_service(name),
            )
        };
        if !service.ports.is_empty() && !loopback_ports {
            refuse(
                "ports",
                "This graph driver has no enrolled port publication.",
                "Start through hack up so it owns the loopback publishers, or remove ports.",
            );
        }
        if service.labels.keys().any(|key| {
            !(routing_enrolled && service.routing.is_some() && routes::recognized(key))
                && !(service.one_shot && key == "hack.service.one-shot")
                && !(service.inert_route_labels
                    && service.routing.is_none()
                    && matches!(key.as_str(), "caddy" | "caddy.tls"))
                && !crate::project::inert_metadata_label(key)
                && !(service.dependency_cache.is_some()
                    && matches!(
                        key.as_str(),
                        "hack.dependencies.cache-volume"
                            | "hack.dependencies.lockfiles"
                            | "hack.dependencies.runtime-files"
                            | "hack.dependencies.bootstrap"
                    ))
        }) {
            refuse(
                "labels",
                "The service has labels the graph driver cannot apply.",
                "Remove unsupported router or ownership labels; keep supported Caddy, one-shot and dependency-cache declarations. Use Compose if another router needs these labels.",
            );
        }
        if service
            .logging
            .as_ref()
            .is_some_and(|logging| logging.driver == "[unsupported]")
        {
            refuse(
                "logging.driver",
                "The service selects an external logging driver.",
                "Remove logging or use json-file, local or none. Native retains bounded container logs; use hack logs.",
            );
        }
        if service.platform.as_deref().is_some_and(|p| {
            !guest.admits_declared(p, POOL_HOST && service.amd64_emulation.is_some())
        }) {
            let (message, fix) = platform_refusal(guest, POOL_HOST);
            refuse("platform", message, fix);
        }
        if service.network_mode == "project-networks" {
            if service.networks.is_empty()
                || service.networks.len() > MAX_NETWORKS
                || service.networks.iter().collect::<BTreeSet<_>>().len() != service.networks.len()
            {
                refuse(
                    "networks",
                    "The service needs between one and 32 distinct project networks.",
                    "Attach the service to at least one declared network and remove duplicate or excess attachments.",
                );
            }
            for network in &service.networks {
                if !plan
                    .networks
                    .get(network)
                    .is_some_and(|n| n.driver == "bridge")
                {
                    refuse(
                        "networks",
                        "A service network is undeclared or does not use the bridge driver.",
                        "Declare each attached network with the bridge driver, or select an isolated-network adaptation for a supported external network.",
                    );
                }
                networks.insert(network.clone());
            }
        } else if service.network_mode != "none" || !service.networks.is_empty() {
            refuse(
                "network_mode",
                "The service network mode cannot be combined with its network attachments.",
                "Remove network_mode and use project networks, or use none with no network attachments. Namespace sharing requires Compose.",
            );
        }
        for mount in &service.mounts {
            if mount.subpath.as_deref().is_some_and(|value| {
                mount.kind != "volume" || !project::valid_volume_subpath(value)
            }) {
                refuse(
                    "volumes.volume.subpath",
                    "A mount subpath is not a safe named-volume-relative directory.",
                    "Use subpath only on a named volume, with a nonempty relative path and no dot, parent or empty components.",
                );
            }
            if mount.kind == "bind" {
                continue;
            }
            // The review already reported this mount as `unresolved_mount_source`.
            // Still refuse it, but say so, so it does not read as a second,
            // volume-related problem (an anonymous volume is a declared one).
            if mount.kind == "unresolved" {
                refuse(
                    "volumes",
                    "A mount source is interpolated or home-relative and was not resolved (unresolved_mount_source).",
                    "Fix the unresolved_mount_source finding for this service: use a recognized credential adapter, or a path relative to the project.",
                );
                continue;
            }
            if mount.kind != "volume" || !plan.volumes.contains_key(&mount.source) {
                refuse(
                    "volumes",
                    "A mount is neither a bind nor a declared named volume.",
                    "Declare the named volume at top level, or use a supported bind mount. Other mount types require Compose.",
                );
            }
            volumes.insert(mount.source.clone());
        }
        // Omitted limits share the already-admitted VM pool; only explicit limits
        // count toward graph reservations. Docker represents omitted caps as zero.
        let memory = service.limits.memory_bytes.unwrap_or(0);
        let cpus = service.limits.cpus.unwrap_or(0.0);
        if !findings.is_empty() && first_error.is_none() {
            first_error = Some(unsupported());
        }
        if service
            .limits
            .memory_bytes
            .is_some_and(|value| !(16 * 1024 * 1024..=MAX_MEMORY_BYTES).contains(&value))
            || service
                .limits
                .cpus
                .is_some_and(|value| !value.is_finite() || !(0.1..=2.0).contains(&value))
            || service.limits.pids.is_some_and(|p| p > 128)
            || service
                .limits
                .shared_memory_bytes
                .is_some_and(|v| !(1..=1024 * 1024 * 1024).contains(&v))
            || service
                .stop_grace_period_nanos
                .is_some_and(|n| n > 30_000_000_000)
        {
            first_error.get_or_insert_with(|| {
                error(
                    "graph_budget",
                    "A service exceeds the bounded graph profile.",
                )
                .with_service(name)
            });
        }
        // ShmSize is a tmpfs ceiling, not preallocated RSS. Its actual usage is
        // already constrained by an explicit container memory cap or the VM pool.
        total_memory = total_memory.saturating_add(memory);
        total_cpus += cpus;
    }
    if let Some(error) = first_error {
        return Err(if error.code == "graph_subset" {
            error.with_configuration_refusals(findings)
        } else {
            error
        });
    }
    if networks.len() > MAX_NETWORKS
        || volumes.len() > MAX_VOLUMES
        || total_memory > MAX_TOTAL_MEMORY_BYTES
        || total_cpus > 4.0
    {
        return Err(error(
            "graph_budget",
            "Graph exceeds 32 networks, 16 volumes, four CPUs or the development guest memory reservation budget.",
        ));
    }
    Ok((networks, volumes))
}
pub(super) fn prepare_delivery(
    inputs: ExecutionInputs,
    readiness: &BTreeMap<String, Condition>,
    run: &str,
    owner: &str,
    source: Option<&source::Inputs>,
    options: DeliveryOptions,
) -> Result<Prepared, CandidateError> {
    prepare_with_ownership(inputs, readiness, run, owner, source, options, None)
}

pub(super) fn prepare_with_ownership(
    inputs: ExecutionInputs,
    readiness: &BTreeMap<String, Condition>,
    run: &str,
    owner: &str,
    source: Option<&source::Inputs>,
    options: DeliveryOptions,
    current: Option<&Receipt>,
) -> Result<Prepared, CandidateError> {
    let DeliveryOptions {
        environment: delivery,
        dependency_hosts,
        routing_enrolled,
        loopback_ports,
    } = options;
    if inputs.requires_managed_environment() && !delivery {
        return Err(unsupported());
    }
    if !dependency_hosts
        && inputs
            .services
            .values()
            .any(|service| !service.extra_hosts.is_empty())
    {
        return Err(super::dependency_hosts::refused());
    }
    let plan = &inputs.review.plan;
    let managed_services = plan
        .services
        .keys()
        .filter(|name| inputs.service_requires_managed_environment(name))
        .cloned()
        .collect();
    let host_services = inputs
        .services
        .iter()
        .filter(|(_, service)| !service.extra_hosts.is_empty())
        .map(|(name, _)| name.clone())
        .collect();
    let FileLocalAdmission {
        graph,
        networks,
        volumes,
        publications,
        restart_policies,
        capabilities,
    } = file_local_admission(FileLocalContext {
        plan,
        readiness,
        managed_services: &managed_services,
        host_services: &host_services,
        routing_enrolled,
        loopback_ports,
    })
    .map_err(|errors| errors.into_iter().next().unwrap_or_else(unsupported))?;
    let dependency_cache::Resolved {
        current: caches,
        legacy: legacy_caches,
    } = if plan
        .services
        .values()
        .any(|service| service.active && service.dependency_cache.is_some())
    {
        let source = source.ok_or_else(|| {
            error(
                "graph_cache_source",
                "Dependency caches require an explicitly verified source publication.",
            )
        })?;
        let scope = source.binding.cache_scope.as_ref().map_or_else(
            || dependency_cache::scope(&plan.source),
            |scope| scope.scope(&plan.source),
        )?;
        dependency_cache::resolve_with_legacy(
            plan,
            source.current_manifest.as_ref().unwrap_or(&source.manifest),
            &scope,
            &inputs.services,
        )?
    } else {
        dependency_cache::Resolved {
            current: BTreeMap::new(),
            legacy: BTreeMap::new(),
        }
    };
    for service in plan.services.values().filter(|s| s.active) {
        // Acquisition binds these inputs; a model-only review cannot grant them.
        if service.image.as_deref().is_none_or(|v| !image_id(v)) {
            return Err(unsupported());
        }
        for mount in service.mounts.iter().filter(|m| m.kind == "bind") {
            if (!mount.read_only && !source.is_some_and(|s| s.binding.shared.is_some()))
                || !source.is_some_and(|s| s.paths.contains_key(&mount.source))
            {
                return Err(unsupported());
            }
        }
    }
    let mut resources = BTreeMap::new();
    let mut used_names: BTreeSet<String> = current
        .into_iter()
        .flat_map(|receipt| receipt.resources.values().map(|r| r.name.clone()))
        .collect();
    let mut resource_name = |kind: Kind, key: &str, index: usize| {
        if let Some(owned) =
            current.and_then(|receipt| receipt.resources.get(&format!("{}:{key}", kind.word())))
        {
            return Ok(owned.name.clone());
        }
        let prefix = format!("hkg-{run}-{}-", kind.word());
        (index..64)
            .chain(0..index)
            .map(|slot| format!("{prefix}{slot}"))
            .find(|candidate| used_names.insert(candidate.clone()))
            .ok_or_else(|| error("graph_budget", "No graph resource name is available."))
    };
    let plan_id = current.map_or(inputs.review.plan_id.as_str(), |receipt| &receipt.plan_id);
    for (kind, entries) in [(Kind::Network, networks), (Kind::Volume, volumes)] {
        for (index, key) in entries.into_iter().enumerate() {
            let cache = (kind == Kind::Volume).then(|| caches.get(&key)).flatten();
            let disposable_caches = if kind == Kind::Volume {
                plan.volumes[&key].disposable_caches.clone()
            } else {
                Vec::new()
            };
            let resource = Resource {
                routing: None,
                loopback_ports: Vec::new(),
                networks: None,
                outbound: kind == Kind::Network && !plan.networks[&key].internal,
                cache: cache.cloned(),
                cache_provenance: None,
                disposable_caches,
                restart_policy: None,
                kind,
                key: key.clone(),
                name: match cache {
                    Some(cache) => cache.name(),
                    None => resource_name(kind, &key, index)?,
                },
                id: None,
                cleanup_observed_create: false,
                image: None,
                phase: "reserved".into(),
                amd64_emulation: None,
            };
            resources.insert(format!("{}:{key}", kind.word()), resource);
        }
    }
    let mut configs = BTreeMap::new();
    let mut default_health_cadence = BTreeMap::new();
    let mut probes = BTreeMap::new();
    for (index, (name, service)) in plan.services.iter().filter(|(_, s)| s.active).enumerate() {
        let values = &inputs.services[name];
        let image = service.image.as_ref().expect("checked image");
        let resource = Resource {
            routing: service.routing.clone(),
            loopback_ports: publications.get(name).cloned().unwrap_or_default(),
            networks: Some(service.networks.clone()),
            outbound: false,
            cache: None,
            cache_provenance: None,
            disposable_caches: Vec::new(),
            restart_policy: restart_policies.get(name).copied(),
            kind: Kind::Container,
            key: name.clone(),
            name: resource_name(Kind::Container, name, index)?,
            id: None,
            cleanup_observed_create: false,
            image: Some(image.clone()),
            phase: "reserved".into(),
            amd64_emulation: service.amd64_emulation,
        };
        let labels = labels(owner, run, &plan.namespace, plan_id, &resource);
        let network_names = resources
            .values()
            .filter(|resource| resource.kind == Kind::Network)
            .map(|resource| (resource.key.clone(), resource.name.clone()))
            .collect();
        let (network, mut endpoints) = network_config(name, &service.networks, &network_names)?;
        add_network_aliases(
            name,
            &mut endpoints,
            &service.network_aliases,
            &network_names,
        )?;
        // Resolved extra_hosts entries shadow DNS inside this container; a
        // name the service also owns as a network alias would have two owners.
        if values.extra_hosts.keys().any(|host| {
            service
                .network_aliases
                .values()
                .any(|aliases| aliases.contains(host))
        }) {
            return Err(error(
                "graph_network_alias",
                "A network alias cannot also be one of the service's extra_hosts names; values omitted.",
            ));
        }
        let mounts: Vec<_> = service.mounts.iter().map(|m| {
            if m.kind == "bind" {
                let source = source.expect("validated source");
                // Installers must read immutable inputs so a host edit cannot poison
                // a content-keyed cache while installation is in progress.
                let frozen_initializer = source.binding.shared.is_some() && service.dependency_cache.is_some();
                let path = if frozen_initializer {
                    let root = format!("/storage/hack-source/{}/{}/tree", plan.namespace, source.manifest.revision);
                    if m.source == "." { root } else { format!("{root}/{}", m.source) }
                } else { source.paths[&m.source].clone() };
                json!({"Type":"bind","Source":path,"Target":m.target,"ReadOnly":frozen_initializer || m.read_only,"BindOptions":{"Propagation":"rprivate"}})
            } else {
                { let mut mount = json!({"Type":"volume","Source":resources[&format!("volume:{}",m.source)].name,"Target":m.target,"ReadOnly":m.read_only});
                if let Some(subpath) = &m.subpath { mount["VolumeOptions"] = json!({"Subpath":subpath,"NoCopy":true}); } mount }
            }
        }).collect();
        // Writable roots are container-owned layers, not writable source binds.
        // Their contents are discarded when the container is removed; durable data uses named volumes.
        let mut config = container_base(image, labels);
        config["HostConfig"]["RestartPolicy"] =
            super::restart_policy::RestartPolicy::engine(resource.restart_policy.as_ref());
        for (field, value) in [
            ("NetworkMode", json!(network)),
            ("Memory", json!(service.limits.memory_bytes.unwrap_or(0))),
            (
                "NanoCpus",
                json!((service.limits.cpus.unwrap_or(0.0) * 1e9) as u64),
            ),
            ("ReadonlyRootfs", json!(service.read_only)),
            ("Init", json!(service.init)),
            ("Mounts", json!(mounts)),
            (
                "ShmSize",
                json!(service.limits.shared_memory_bytes.unwrap_or(67108864)),
            ),
        ] {
            config["HostConfig"][field] = value;
        }
        // An omitted Compose pids_limit leaves the engine default unchanged.
        // Threads count toward this limit, so inventing a cap can stall dev servers.
        if let Some(pids) = service.limits.pids {
            config["HostConfig"]["PidsLimit"] = json!(pids);
        }
        // Writable image roots retain their ordinary /tmp capacity and execution
        // semantics (installers extract and run tools there). Only explicit
        // read-only roots need this bounded, non-executable scratch mount.
        if service.read_only {
            config["HostConfig"]["Tmpfs"] = json!({"/tmp":"rw,noexec,nosuid,size=16777216"});
        }
        // Compose-file services get Docker's default capability set adjusted by the
        // reviewed cap_add/cap_drop, emitted explicitly after CapDrop ALL so the request
        // never depends on the engine's implicit default. no-new-privileges stays set.
        let mut capabilities = capabilities[name].clone();
        // Virtiofs preserves the host uid. Root services need DAC_OVERRIDE to
        // traverse/write an explicitly shared tree owned by that uid, so it is kept
        // even when cap_drop removes it. Read-only mounts still enforce read-only access.
        if source.is_some_and(|s| s.binding.shared.is_some())
            && service.dependency_cache.is_none()
            && service.mounts.iter().any(|m| m.kind == "bind")
            && !capabilities.iter().any(|name| name == "CAP_DAC_OVERRIDE")
        {
            capabilities.push("CAP_DAC_OVERRIDE".into());
            capabilities.sort();
        }
        config["HostConfig"]["CapAdd"] = json!(capabilities);
        // Only explicitly compiled public values enter engine metadata. Bare/null
        // managed inputs are delivered separately by the private launcher.
        // Omit Env when empty so image defaults remain the engine's responsibility.
        if !values.environment.is_empty() {
            config["Env"] = json!(values.environment);
        }
        if !values.extra_hosts.is_empty() {
            config["HostConfig"]["ExtraHosts"] = json!(
                values
                    .extra_hosts
                    .iter()
                    .map(|(name, target)| format!("{name}:{target}"))
                    .collect::<Vec<_>>()
            );
        }
        if !service.exposed_ports.is_empty() {
            let ports: serde_json::Map<String, Value> = service
                .exposed_ports
                .iter()
                .map(|port| {
                    (
                        if port.contains('/') {
                            port.clone()
                        } else {
                            format!("{port}/tcp")
                        },
                        json!({}),
                    )
                })
                .collect();
            config["ExposedPorts"] = Value::Object(ports);
        }
        if network != "none" {
            config["NetworkingConfig"] = json!({"EndpointsConfig":endpoints});
        }
        if let Some(argv) = &values.entrypoint {
            config["Entrypoint"] = json!(argv);
            if values.command.is_none() {
                config["Cmd"] = json!([]);
            }
        }
        if let Some(argv) = &values.command {
            config["Cmd"] = json!(argv);
        }
        if let Some(user) = &values.user {
            config["User"] = json!(user);
        }
        if let Some(dir) = &service.working_dir {
            config["WorkingDir"] = json!(dir);
        }
        // Compose `stdin_open` keeps stdin open so it never reaches EOF. Host
        // input is never attached and no pseudo-terminal is allocated, even for
        // `tty: true` (reviewed with a warning), so logs stay multiplexed.
        if service
            .interactive
            .as_ref()
            .is_some_and(|interactive| interactive.stdin_open)
        {
            config["OpenStdin"] = json!(true);
            config["StdinOnce"] = json!(false);
            config["AttachStdin"] = json!(false);
            config["Tty"] = json!(false);
        }
        if let Some(signal) = &service.stop_signal {
            config["StopSignal"] = json!(signal);
        }
        config["StopTimeout"] = json!(
            service
                .stop_grace_period_nanos
                .unwrap_or(10_000_000_000)
                .div_ceil(1_000_000_000)
        );
        if let Some(probe) = service
            .healthcheck
            .as_ref()
            .and_then(|h| h.native_http.as_ref())
        {
            launcher::identity(&config)?;
            probes.insert(name.clone(), probe.clone());
            config["Healthcheck"] = json!({"Test":["NONE"]});
        } else if let Some(health) = &service.healthcheck {
            let mut value = json!({});
            if !health.disabled && health.start_interval_nanos.is_none() {
                default_health_cadence.insert(
                    name.clone(),
                    DefaultHealthCadence {
                        period: health.start_period_nanos.is_none(),
                        data_volumes: BTreeSet::new(),
                    },
                );
            }
            if let Some(test) = &values.health_test {
                value["Test"] = json!(test);
            }
            // A declared check that says nothing about startup gets the fast first check
            // (HACK-2443). A disabled check gets nothing.
            let startup = |declared: Option<u64>, default: u64| {
                declared.or((!health.disabled).then_some(default))
            };
            for (key, value_nanos) in [
                ("Interval", health.interval_nanos),
                ("Timeout", health.timeout_nanos),
                (
                    "StartPeriod",
                    startup(
                        health.start_period_nanos,
                        crate::project::DEFAULT_START_PERIOD_NANOS,
                    ),
                ),
                (
                    "StartInterval",
                    startup(
                        health.start_interval_nanos,
                        crate::project::DEFAULT_START_INTERVAL_NANOS,
                    ),
                ),
            ] {
                if let Some(nanos) = value_nanos {
                    value[key] = json!(nanos);
                }
            }
            if let Some(retries) = health.retries {
                value["Retries"] = json!(retries);
            }
            config["Healthcheck"] = value;
        }
        configs.insert(name.clone(), config);
        resources.insert(format!("container:{name}"), resource);
    }
    let cache_initializers = plan
        .services
        .iter()
        .filter(|(_, s)| s.active)
        .filter_map(|(name, s)| {
            s.dependency_cache
                .as_ref()
                .filter(|c| c.bootstrap)
                .map(|c| (name.clone(), c.volume.clone()))
        })
        .collect();
    Ok(Prepared {
        cache_initializers,
        legacy_caches,
        graph,
        configs,
        default_health_cadence,
        probes,
        resources,
        namespace: plan.namespace.clone(),
        plan_id: plan_id.to_owned(),
    })
}

pub(super) struct DefaultHealthCadence {
    pub period: bool,
    pub data_volumes: BTreeSet<String>,
}

impl DefaultHealthCadence {
    pub(super) fn apply(&self, config: &mut Value, created: &BTreeSet<String>) {
        if !self.data_volumes.is_disjoint(created) {
            use_authored_health_cadence(config, self.period);
        }
    }
}

pub(super) fn data_health_volumes(
    config: &Value,
    resources: &BTreeMap<String, Resource>,
    image_volumes: &Value,
) -> BTreeSet<String> {
    let image_targets = image_volumes
        .as_object()
        .into_iter()
        .flat_map(|volumes| volumes.keys())
        .map(|target| image_volumes::normalized(target))
        .collect::<BTreeSet<_>>();
    config["HostConfig"]["Mounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|mount| mount["Type"] == "volume")
        .filter_map(|mount| {
            let source = mount["Source"].as_str()?;
            let volume = resources
                .values()
                .find(|resource| resource.kind == Kind::Volume && resource.name == source)?;
            // Source copies are binds, and both current and legacy dependency caches
            // have a cache binding. An anonymous Compose mount counts only if it
            // covers a data target declared by the verified image.
            (volume.cache.is_none()
                && (!volume.key.starts_with(crate::project::ANONYMOUS_PREFIX)
                    || mount["Target"].as_str().is_some_and(|target| {
                        image_targets.contains(&image_volumes::normalized(target))
                    })))
            .then(|| source.to_owned())
        })
        .collect()
}

pub(super) fn use_authored_health_cadence(config: &mut Value, default_period: bool) {
    if let Some(health) = config["Healthcheck"].as_object_mut() {
        health.remove("StartInterval");
        if default_period {
            health.remove("StartPeriod");
        }
    }
}

/// Primary network preserves declaration order; every declared network receives
/// the service DNS alias. An empty declaration is the already-validated none mode.
pub(super) fn network_config(
    service: &str,
    networks: &[String],
    names: &BTreeMap<String, String>,
) -> Result<(String, Value), CandidateError> {
    if networks.len() > MAX_NETWORKS {
        return Err(unsupported());
    }
    let mut seen = BTreeSet::new();
    let mut endpoints = serde_json::Map::new();
    let mut primary = "none".to_owned();
    for (index, key) in networks.iter().enumerate() {
        if !seen.insert(key) {
            return Err(unsupported());
        }
        let name = names.get(key).ok_or_else(unsupported)?;
        if index == 0 {
            primary = name.clone();
        }
        if endpoints
            .insert(name.clone(), json!({"Aliases":[service]}))
            .is_some()
        {
            return Err(unsupported());
        }
    }
    Ok((primary, Value::Object(endpoints)))
}

/// Append a service's reviewed extra aliases after its service-name alias on
/// each declared attachment. Review already enforced one owner per name; this
/// refuses a plan whose aliases name an undeclared attachment or exceed the
/// reviewed bound rather than publishing a partial alias set.
pub(super) fn add_network_aliases(
    service: &str,
    endpoints: &mut Value,
    aliases: &BTreeMap<String, Vec<String>>,
    names: &BTreeMap<String, String>,
) -> Result<(), CandidateError> {
    for (key, extra) in aliases {
        if extra.is_empty()
            || extra.len() > crate::project::MAX_NETWORK_ALIASES
            || extra.iter().any(|alias| alias == service)
            || extra.iter().collect::<BTreeSet<_>>().len() != extra.len()
        {
            return Err(unsupported());
        }
        let name = names.get(key).ok_or_else(unsupported)?;
        let entry = endpoints.get_mut(name).ok_or_else(unsupported)?;
        entry["Aliases"] = json!(
            std::iter::once(service)
                .chain(extra.iter().map(String::as_str))
                .collect::<Vec<_>>()
        );
    }
    Ok(())
}

/// Identity check for one owned attachment: the observed endpoint must still
/// answer to the service name and to every alias compiled for it. Engines may
/// add their own aliases (such as a short container ID); those are ignored.
pub(super) fn endpoint_aliases_present(service: &str, compiled: &Value, observed: &Value) -> bool {
    observed["Aliases"].as_array().is_some_and(|observed| {
        observed.iter().any(|alias| alias == service)
            && compiled["Aliases"]
                .as_array()
                .is_some_and(|compiled| compiled.iter().all(|alias| observed.contains(alias)))
    })
}

/// The guest this host runs. Hosts without one keep the arm64 rule, since the
/// shared pool is the only engine whose plans they can still review.
fn host_guest() -> ImagePlatform {
    crate::provider::direct_vmm::host::guest_platform().unwrap_or_default()
}

/// Only the shared pool translates amd64, and it never runs on Linux.
const POOL_HOST: bool = cfg!(not(target_os = "linux"));

/// Advice for the engine that this host can run.
fn platform_refusal(guest: ImagePlatform, pool: bool) -> (&'static str, &'static str) {
    match (pool, guest) {
        (true, _) => (
            "The service platform is not admitted by this graph driver.",
            "Remove platform or use an arm64 image; linux/amd64 requires explicit service opt-in under amd64Emulation in the native adaptation.",
        ),
        (false, ImagePlatform::LinuxArm64) => (
            "This host's Direct VM runs linux/arm64 images only.",
            "Remove platform, or set it to linux/arm64 and use an image that publishes that platform.",
        ),
        (false, ImagePlatform::LinuxAmd64) => (
            "This host's Direct VM runs linux/amd64 images only.",
            "Remove platform, or set it to linux/amd64 and use an image that publishes that platform.",
        ),
    }
}

#[cfg(test)]
mod platform_tests {
    use super::*;

    #[test]
    fn platform_advice_names_only_what_the_guest_can_run() {
        let (arm, amd) = (ImagePlatform::LinuxArm64, ImagePlatform::LinuxAmd64);
        assert!(platform_refusal(arm, true).1.contains("amd64Emulation"));
        for guest in [arm, amd] {
            let (message, fix) = platform_refusal(guest, false);
            assert!(message.contains(guest.name()) && fix.contains(guest.name()));
            assert!(!fix.contains("Emulation"));
        }
    }
}

#[cfg(test)]
mod network_tests {
    use super::*;

    #[test]
    fn emits_all_endpoints_and_preserves_first_declared_primary() {
        let names = BTreeMap::from([
            ("back".into(), "owned-back".into()),
            ("front".into(), "owned-front".into()),
        ]);
        let (primary, endpoints) =
            network_config("search", &["front".into(), "back".into()], &names).unwrap();
        assert_eq!(primary, "owned-front");
        assert_eq!(
            endpoints,
            json!({"owned-back":{"Aliases":["search"]},"owned-front":{"Aliases":["search"]}})
        );
        assert_eq!(
            network_config("search", &[], &names).unwrap(),
            ("none".into(), json!({}))
        );
    }

    #[test]
    fn appends_reviewed_aliases_only_on_their_attachment() {
        let names = BTreeMap::from([
            ("back".into(), "owned-back".into()),
            ("front".into(), "owned-front".into()),
        ]);
        let (_, mut endpoints) =
            network_config("search", &["front".into(), "back".into()], &names).unwrap();
        let aliases = BTreeMap::from([(
            "back".into(),
            vec!["index.internal".into(), "search-app-1".into()],
        )]);
        add_network_aliases("search", &mut endpoints, &aliases, &names).unwrap();
        assert_eq!(
            endpoints,
            json!({
                "owned-back":{"Aliases":["search","index.internal","search-app-1"]},
                "owned-front":{"Aliases":["search"]}
            })
        );
        let (_, mut endpoints) = network_config("search", &["front".into()], &names).unwrap();
        for invalid in [
            BTreeMap::from([("back".into(), vec!["other".into()])]),
            BTreeMap::from([("front".into(), vec![])]),
            BTreeMap::from([("front".into(), vec!["search".into()])]),
            BTreeMap::from([("front".into(), vec!["a".into(), "a".into()])]),
            BTreeMap::from([(
                "front".into(),
                (0..=crate::project::MAX_NETWORK_ALIASES)
                    .map(|i| format!("a{i}"))
                    .collect(),
            )]),
        ] {
            assert!(add_network_aliases("search", &mut endpoints, &invalid, &names).is_err());
        }
        assert_eq!(endpoints, json!({"owned-front":{"Aliases":["search"]}}));
    }

    #[test]
    fn identity_requires_every_compiled_alias() {
        let compiled = json!({"Aliases":["search","index.internal"]});
        assert!(endpoint_aliases_present(
            "search",
            &compiled,
            &json!({"Aliases":["search","index.internal","0123456789ab"]})
        ));
        for observed in [
            json!({"Aliases":["search"]}),
            json!({"Aliases":["index.internal"]}),
            json!({"Aliases":null}),
            json!({}),
        ] {
            assert!(!endpoint_aliases_present("search", &compiled, &observed));
        }
        // Graphs compiled before extra aliases expect only the service name.
        assert!(endpoint_aliases_present(
            "search",
            &json!({"Aliases":["search"]}),
            &json!({"Aliases":["search","0123456789ab"]})
        ));
    }

    #[test]
    fn refuses_missing_duplicate_and_over_budget_networks() {
        let names = (0..=MAX_NETWORKS)
            .map(|i| (format!("n{i}"), format!("owned-{i}")))
            .collect::<BTreeMap<_, _>>();
        assert!(network_config("s", &["missing".into()], &names).is_err());
        assert!(network_config("s", &["n0".into(), "n0".into()], &names).is_err());
        let selected = names.keys().cloned().collect::<Vec<_>>();
        assert!(network_config("s", &selected, &names).is_err());
        assert_eq!(
            network_config("s", &selected[..MAX_NETWORKS], &names)
                .unwrap()
                .1
                .as_object()
                .unwrap()
                .len(),
            MAX_NETWORKS
        );
    }
}

#[cfg(test)]
mod compose_field_tests {
    use super::*;
    use crate::{Candidate, project::PlanOptions};
    use std::path::Path;

    fn prepared(document: &Value) -> Result<Prepared, CandidateError> {
        let fixture = super::super::tests::Fixture::new();
        let candidate_root = super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&candidate_root.0).unwrap();
        state::write(&fixture.0.join("compose.yaml"), document).unwrap();
        let options = || PlanOptions {
            branch: None,
            project: &fixture.0,
            compose_file: Path::new("compose.yaml"),
            profiles: &[],
        };
        let review = project::plan(&candidate, options())?;
        let inputs =
            project::inputs::compile(&candidate, options(), &review.plan_id, &BTreeMap::new())?;
        prepare(
            inputs,
            &BTreeMap::from([("web".into(), Condition::Started)]),
            &"a".repeat(32),
            &"b".repeat(32),
            None,
        )
    }

    fn document(web: Value) -> Value {
        let mut service = json!({"image":format!("sha256:{}","a".repeat(64)),"command":["/bin/app"],"networks":["private"]});
        for (key, value) in web.as_object().unwrap() {
            service[key] = value.clone();
        }
        json!({"services":{"web":service},"networks":{"private":{"internal":true}}})
    }

    #[test]
    fn an_unresolved_mount_is_refused_as_that_and_an_anonymous_volume_is_admitted() {
        let fixture = super::super::tests::Fixture::new();
        let candidate_root = super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&candidate_root.0).unwrap();
        let options = || PlanOptions {
            branch: None,
            project: &fixture.0,
            compose_file: Path::new("compose.yaml"),
            profiles: &[],
        };
        // An anonymous volume beside a home-relative credential mount.
        state::write(
            &fixture.0.join("compose.yaml"),
            &document(
                json!({"volumes":["~/.config/tool/credentials.json:/config/c.json:ro","/cache"]}),
            ),
        )
        .unwrap();
        let plan = project::plan(&candidate, options()).unwrap().plan;
        let wire =
            serde_json::to_value(declared_configuration(&plan, true, true).unwrap_err()).unwrap();
        let refusals = wire["configuration_refusals"].as_array().unwrap();
        assert_eq!(refusals.len(), 1, "{wire}");
        assert_eq!(refusals[0]["field"], "volumes");
        assert!(
            refusals[0]["message"]
                .as_str()
                .unwrap()
                .contains("unresolved_mount_source")
        );
        assert!(!wire.to_string().contains("credentials.json"));
        // Without the credential mount, the anonymous volume alone is admitted.
        state::write(
            &fixture.0.join("compose.yaml"),
            &document(json!({"volumes":["/cache"]})),
        )
        .unwrap();
        let plan = project::plan(&candidate, options()).unwrap().plan;
        assert!(
            plan.volumes
                .keys()
                .any(|name| name.starts_with("hack-anonymous-"))
        );
        declared_configuration(&plan, true, true).unwrap();
    }

    #[test]
    fn subset_reports_all_services_and_keeps_the_first_error_precedence() {
        let fixture = super::super::tests::Fixture::new();
        let candidate_root = super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&candidate_root.0).unwrap();
        state::write(&fixture.0.join("compose.yaml"), &document(json!({}))).unwrap();
        let mut plan = project::plan(
            &candidate,
            PlanOptions {
                branch: None,
                project: &fixture.0,
                compose_file: Path::new("compose.yaml"),
                profiles: &[],
            },
        )
        .unwrap()
        .plan;
        let mut bad = plan.services["web"].clone();
        bad.platform = Some("private-sentinel".into());
        bad.network_mode = "private-sentinel".into();
        bad.limits.memory_bytes = Some(u64::MAX);
        plan.services.insert("api".into(), bad.clone());
        plan.services.insert("web".into(), bad);
        let error = declared_configuration(&plan, true, true).unwrap_err();
        assert_eq!(error.code, "graph_subset");
        let wire = serde_json::to_value(error).unwrap();
        for service in ["api", "web"] {
            for field in ["platform", "network_mode"] {
                assert!(
                    wire["configuration_refusals"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|item| item["service"] == service && item["field"] == field)
                );
            }
        }
        assert!(!wire.to_string().contains("private-sentinel"));
        // An earlier service budget still wins over a later subset error.
        let first = plan.services.get_mut("api").unwrap();
        first.platform = None;
        first.network_mode = "project-networks".into();
        let budget = declared_configuration(&plan, true, true).unwrap_err();
        assert_eq!(budget.code, "graph_budget");
        assert_eq!(budget.service.as_deref(), Some("api"));
    }

    #[test]
    fn stdin_open_keeps_unattached_stdin_and_never_allocates_a_terminal() {
        for (fields, open) in [
            (json!({"stdin_open":true}), true),
            (json!({"stdin_open":true,"tty":true}), true),
            (json!({"tty":true}), false),
            (json!({}), false),
        ] {
            let prepared = prepared(&document(fields.clone())).unwrap();
            let config = &prepared.configs["web"];
            if open {
                assert_eq!(config["OpenStdin"], true, "{fields}");
                assert_eq!(config["StdinOnce"], false);
                assert_eq!(config["AttachStdin"], false);
                assert_eq!(config["Tty"], false);
            } else {
                for key in ["OpenStdin", "StdinOnce", "AttachStdin", "Tty"] {
                    assert!(config.get(key).is_none(), "{fields} {key}");
                }
            }
        }
    }

    #[test]
    fn duplicate_hack_aliases_name_the_review_blocker() {
        let fixture = super::super::tests::Fixture::new();
        let home = super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&home.0).unwrap();
        let mut input = document(json!({"networks":["hack-dev"]}));
        input["networks"] =
            json!({"hack-dev":{"external":true},"edge":{"external":{"name":"hack-dev"}}});
        state::write(&fixture.0.join("compose.yaml"), &input).unwrap();
        let report = project::plan(
            &candidate,
            PlanOptions {
                branch: None,
                project: &fixture.0,
                compose_file: Path::new("compose.yaml"),
                profiles: &[],
            },
        )
        .unwrap();
        assert!(
            report
                .plan
                .diagnostics
                .iter()
                .any(|d| d.code == "duplicate_hack_network" && d.severity == "error")
        );
        assert!(!report.plan.enrollment_compatible);
    }

    #[test]
    fn hack_compose_metadata_never_supplies_engine_ownership_or_external_networks() {
        let mut input = document(
            json!({"networks":["hack-dev","hack-logging"],"labels":{"com.docker.compose.project":"forged-owner","io.hack-local.owner":"forged-owner","hack.owner":"forged-owner"}}),
        );
        input["networks"] = json!({"hack-dev":{"external":true},"hack-logging":{"external":true}});
        let result = prepared(&input).unwrap();
        let encoded = serde_json::to_string(&result.configs).unwrap();
        assert!(!encoded.contains("forged-owner"));
        assert_ne!(
            result.configs["web"]["Labels"]["io.hack-local.owner"],
            "forged-owner"
        );
        assert!(result.resources.contains_key("network:hack-dev"));
        assert!(result.resources.contains_key("network:hack-logging"));
        input["networks"]["edge"] = json!({"external":{"name":"hack-dev"}});
        assert_eq!(
            prepared(&input).err().unwrap().code,
            "execution_incompatible"
        );
        input["networks"].as_object_mut().unwrap().remove("edge");
        input["networks"]["hack-dev"]["name"] = json!("foreign");
        assert_eq!(
            prepared(&input).err().unwrap().code,
            "execution_incompatible"
        );
    }

    #[test]
    fn inert_route_labels_are_admitted_without_a_route_and_partial_forms_refuse() {
        let inert = prepared(&document(
            json!({"labels":{"caddy":"web.example","caddy.tls":"internal"}}),
        ))
        .unwrap();
        assert!(inert.resources["container:web"].routing.is_none());
        let labels = inert.configs["web"]["Labels"].as_object().unwrap();
        assert!(labels.keys().all(|key| !key.starts_with("caddy")));
        for labels in [
            json!({"caddy":"web.example"}),
            json!({"caddy.tls":"internal"}),
            json!({"caddy":"web.example","caddy.tls":"internal","caddy.header":"x"}),
        ] {
            let error = prepared(&document(json!({ "labels": labels })))
                .err()
                .unwrap();
            assert_eq!(error.code, "execution_incompatible", "{labels}");
        }
    }
}
