//! Lower the same pinned, normalized Compose input as the graph backend.
//! Only a pure compatibility decision may select the pool. An error compiling
//! a selected project, importing an image or reaching a VM is never a retry.
use super::{Candidate, CandidateError, DirectVmmServiceSpec, invalid};
use crate::provider::{image_build::direct, setup::oci_builder};
use crate::{
    project::{
        self, NormalizedComposeOptions, PlanData, ServicePlan,
        execution::{Condition, Graph},
        inputs::{self, ScopedExecutionInputs},
    },
    provider::direct_vmm::{
        PortForwardMapping, ServiceHealthTiming, ServiceMountSpec,
        host::{Features, Limits, direct_platform},
        stack_plan::{
            StackHttpProbe, canonical_oci_stop_signal, user_spec_requests_root,
            validate_service_health_timing,
        },
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub compose_file: PathBuf,
    pub normalized_file: String,
    pub original: String,
    pub plan: String,
    pub profiles: Vec<String>,
    pub shared_source: bool,
    #[serde(default)]
    pub https: bool,
    pub environment: BTreeMap<String, BTreeMap<String, String>>,
    pub builds: Option<BTreeMap<String, direct::Spec>>,
}

#[derive(Clone, Eq, Ord, PartialOrd, PartialEq)]
pub enum Source {
    Bind(PathBuf),
    Volume(String),
}

pub struct Share {
    pub source: Source,
    pub readonly: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) project_host: Option<String>,
    pub service: String,
    pub hostname: String,
    pub target: u16,
}

pub(super) enum Review {
    Compose(Box<ScopedExecutionInputs>),
    #[cfg(feature = "native-config-plan")]
    Authored(Box<crate::provider::graph::native::selection::Selected>),
}

pub struct Prepared {
    pub(super) builds: direct::Builds,
    pub published: BTreeMap<String, Vec<u16>>,
    pub(super) review: Review,
    pub services: Vec<DirectVmmServiceSpec>,
    pub shares: Vec<Share>,
    pub routes: Vec<Route>,
}

impl Prepared {
    pub(super) fn admitted(&self, limits: Limits, https: bool) -> bool {
        limits.admits(Features {
            builds: !self.builds.is_empty(),
            shares: !self.shares.is_empty(),
            https,
            authored: !matches!(self.review, Review::Compose(_)),
        })
    }

    /// Source files behind a live bind can change. The guest can even create
    /// an excluded mount point such as node_modules. Keep the full execution
    /// plan, ignore policy and exact host directories pinned across restart.
    pub(super) fn execution_id(&self, https: bool) -> Result<String, CandidateError> {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::MetadataExt;
        let identity = match &self.review {
            Review::Compose(input) => {
                let mut plan = input.executable.review.plan.clone();
                plan.source_selection.entries.clear();
                plan.source_selection.excluded_paths.clear();
                plan.source_selection.metadata_sha256.clear();
                project::identity(&plan)?
            }
            #[cfg(feature = "native-config-plan")]
            Review::Authored(selected) => super::authored::plan_id(selected.review())?,
        };
        let mut roots = Vec::new();
        for share in &self.shares {
            if let Source::Bind(path) = &share.source {
                crate::reject_aliased_state(path)?;
                let meta = path.symlink_metadata().map_err(state_error)?;
                if !meta.is_dir() {
                    return Err(invalid());
                }
                roots.push((meta.dev(), meta.ino()));
            }
        }
        let bytes = serde_json::to_vec(&("direct-execution-v1", identity, roots, https))
            .map_err(|_| invalid())?;
        Ok(format!("{:x}", crate::Hex(Sha256::digest(bytes))))
    }
}

// Only ports explicitly published in Compose or reviewed as route/probe
// targets reach the host. A native HTTP probe uses the first forward.
fn forward_ports(service: &ServicePlan) -> Vec<PortForwardMapping> {
    let mut ports = Vec::new();
    let mut append = |target: u16, published: Option<u16>| {
        if !ports
            .iter()
            .any(|p: &PortForwardMapping| p.guest_port == target)
        {
            ports.push(PortForwardMapping {
                guest_port: target,
                host_port: published.unwrap_or(0),
            });
        }
    };
    let probe = service
        .healthcheck
        .as_ref()
        .and_then(|h| h.native_http.as_ref());
    for target in probe
        .map(|h| h.port)
        .into_iter()
        .chain(service.routing.as_ref().map(|r| r.port))
    {
        append(
            target,
            service
                .ports
                .iter()
                .find(|p| p.target == target)
                .and_then(|p| p.published),
        );
    }
    for p in &service.ports {
        append(p.target, p.published);
    }
    ports
}

fn eligible_service(name: &str, service: &ServicePlan, build: bool) -> bool {
    let limits = &service.limits;
    name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && service.image.as_ref().is_some_and(|image| {
            if build {
                image == direct::PLACEHOLDER
            } else {
                !image.starts_with("sha256:")
            }
        })
        && service.build.is_none()
        && service.amd64_emulation.is_none()
        && service.platform.as_deref().is_none_or(direct_platform)
        && service.restart == "no"
        && !service.read_only
        && service.capabilities.is_none()
        && service.interactive.is_none()
        && service.logging.is_none()
        && service.dependency_cache.is_none()
        && service.environment_files.is_empty()
        && service.extra_hosts.is_empty()
        && service.network_mode == "project-networks"
        && service.network_aliases.is_empty()
        && service.environment_unsets.is_empty()
        && limits.cpus.is_none()
        && limits.pids.is_none()
        && limits.shared_memory_bytes.is_none()
        && limits
            .memory_bytes
            .is_none_or(|n| n > 0 && n.is_multiple_of(1 << 20) && n <= (1 << 32))
        && service.mounts.len() <= 32
        && service.mounts.iter().all(|m| {
            m.subpath.is_none()
                && matches!(m.kind.as_str(), "bind" | "volume")
                && !["/", "/proc", "/sys", "/dev"].iter().any(|root| {
                    m.target == *root
                        || (*root != "/" && std::path::Path::new(&m.target).starts_with(root))
                })
        })
        && service.ports.iter().all(|p| p.protocol == "tcp")
        && service
            .ports
            .iter()
            .map(|p| p.target)
            .collect::<BTreeSet<_>>()
            .len()
            == service.ports.len()
}

/// Direct services share a loopback namespace. Do not flatten isolated
/// networks or lose a requested Docker-only behavior.
fn compatible(plan: &PlanData, builds: Option<&BTreeMap<String, direct::Spec>>) -> bool {
    let mut images = BTreeSet::new();
    let mut common: Option<BTreeSet<&str>> = None;
    let mut service_count = 0;
    let mut published = BTreeSet::new();
    let mut forwards = BTreeSet::new();
    let mut listeners = BTreeSet::new();
    if plan.registry.is_some()
        || !plan.generated_files.is_empty()
        || plan
            .volumes
            .values()
            .any(|v| !v.disposable_caches.is_empty())
    {
        return false;
    }
    for (name, service) in plan.services.iter().filter(|(_, s)| s.active) {
        let build = builds.is_some_and(|map| map.contains_key(name));
        if !eligible_service(name, service, build) {
            return false;
        }
        service_count += 1;
        if !build {
            images.insert(&service.image);
        }
        let networks: BTreeSet<_> = service
            .networks
            .iter()
            .map(String::as_str)
            .filter(|n| *n != "hack-dev")
            .collect();
        if networks.len() != 1
            || networks
                .iter()
                .any(|n| plan.networks.get(*n).is_none_or(|p| p.internal))
            || common.as_ref().is_some_and(|other| other != &networks)
        {
            return false;
        }
        common = Some(networks);
        let mut ports = BTreeSet::new();
        for port in forward_ports(service) {
            if !forwards.insert(port.guest_port)
                || (port.host_port != 0 && !published.insert(port.host_port))
            {
                return false;
            }
            ports.insert(port.guest_port);
        }
        for port in &service.exposed_ports {
            let Ok(number) = port.trim_end_matches("/tcp").parse::<u16>() else {
                return false;
            };
            ports.insert(number);
        }
        if !ports.is_disjoint(&listeners) {
            return false;
        }
        listeners.extend(ports);
    }
    (1..=32).contains(&service_count)
        && images.len() + builds.map_or(0, BTreeMap::len) <= 26
        && forwards.len() <= 63
}

fn placeholders(plan: &PlanData) -> BTreeSet<&String> {
    plan.services
        .iter()
        .filter_map(|(name, service)| {
            (service.active && service.image.as_deref() == Some(direct::PLACEHOLDER))
                .then_some(name)
        })
        .collect()
}

/// A capability response is not permission to start. The legacy wire carries
/// no build instructions and can never admit or launch a placeholder.
pub(super) fn offers_builder(
    candidate: &Candidate,
    options: NormalizedComposeOptions<'_>,
    input: &Input,
) -> Result<bool, CandidateError> {
    if input.builds.is_some()
        || !options
            .compose_bytes
            .windows(direct::PLACEHOLDER.len())
            .any(|w| w == direct::PLACEHOLDER.as_bytes())
    {
        return Ok(false);
    }
    let report = project::plan_normalized(candidate, options)?;
    if report.plan_id != input.plan || !report.plan.enrollment_compatible {
        return Err(invalid());
    }
    Ok(!placeholders(&report.plan).is_empty() && oci_builder::available(candidate)?)
}

fn health_timing(
    plan: Option<&project::HealthPlan>,
) -> Result<Option<ServiceHealthTiming>, CandidateError> {
    let Some(plan) = plan.filter(|h| !h.disabled) else {
        return Ok(None);
    };
    if let Some(probe) = &plan.native_http {
        // Inferred route availability keeps its prompt initial probe and
        // capped backoff. Explicit HTTP checks use the reviewed cadence.
        if probe.policy.is_some() {
            return Ok(None);
        }
        return Ok(Some(ServiceHealthTiming {
            timeout_ms: Some(probe.timeout_ms),
            interval_ms: Some(probe.interval_ms),
            retries: Some(probe.retries),
            start_period_ms: Some(probe.start_period_ms),
            start_interval_ms: probe
                .start_interval_ms
                .or_else(|| (probe.start_period_ms > 0).then(|| probe.start_interval())),
        }));
    }
    fn milliseconds(nanos: u64) -> Result<u64, CandidateError> {
        nanos
            .is_multiple_of(1_000_000)
            .then_some(nanos / 1_000_000)
            .ok_or_else(timing_error)
    }
    let timing = ServiceHealthTiming {
        interval_ms: plan.interval_nanos.map(milliseconds).transpose()?,
        timeout_ms: plan.timeout_nanos.map(milliseconds).transpose()?,
        retries: plan.retries,
        start_period_ms: plan.start_period_nanos.map(milliseconds).transpose()?,
        start_interval_ms: plan.start_interval_nanos.map(milliseconds).transpose()?,
    };
    Ok((timing != ServiceHealthTiming::default()).then_some(timing))
}

fn timing_error() -> CandidateError {
    CandidateError::new(
        "direct_health_timing",
        "This healthcheck cannot be represented by the project VM. Use supported whole-millisecond durations and a positive start period with start_interval.",
    )
}

pub(super) fn health_command(
    test: Option<&[String]>,
) -> Result<Option<Vec<String>>, CandidateError> {
    Ok(match test {
        None => None,
        Some([kind]) if kind == "NONE" => None,
        Some([kind, command]) if kind == "CMD-SHELL" => {
            Some(vec!["/bin/sh".into(), "-c".into(), command.clone()])
        }
        Some([kind, args @ ..]) if kind == "CMD" && !args.is_empty() => Some(args.to_vec()),
        _ => return Err(invalid()),
    })
}

pub(super) fn share_index(shares: &mut Vec<Share>, source: Source, readonly: bool) -> usize {
    if let Some(index) = shares.iter().position(|share| share.source == source) {
        shares[index].readonly &= readonly;
        return index;
    }
    shares.push(Share { source, readonly });
    shares.len() - 1
}

pub fn compile(
    candidate: &Candidate,
    options: NormalizedComposeOptions<'_>,
    input: &Input,
) -> Result<Option<Prepared>, CandidateError> {
    let report = project::plan_normalized(candidate, options)?;
    if report.plan_id != input.plan || !report.plan.enrollment_compatible {
        return Err(invalid());
    }
    if let Some(builds) = &input.builds
        && (builds.is_empty()
            || placeholders(&report.plan) != builds.keys().collect()
            || !oci_builder::available(candidate)?)
    {
        return Err(invalid());
    }
    if !compatible(&report.plan, input.builds.as_ref()) {
        return Ok(None);
    }
    let Some(builds) =
        direct::Builds::admit(options.project, options.branch, input.builds.as_ref())?
    else {
        return Ok(None);
    };
    let mut compiled = inputs::compile_scoped_normalized(
        candidate,
        options,
        &input.plan,
        &BTreeMap::new(),
        &input.environment,
    )?;
    let report = &mut compiled.executable.review;
    project::review_start_delivery(
        report,
        &compiled
            .managed_environment
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
    )?;
    if !report.start_refusals.is_empty() {
        return Err(report.start_refusals.remove(0));
    }
    let graph = Graph::from_plan(&report.plan, &report.start_readiness)?;
    let mut services = Vec::new();
    let mut shares = Vec::new();
    let mut routes = Vec::new();
    let mut published = BTreeMap::new();
    for (name, goal) in &graph.services {
        let service = &report.plan.services[name];
        let executable = &compiled.executable.services[name];
        published.insert(
            name.clone(),
            service.ports.iter().map(|port| port.target).collect(),
        );
        let mut mounts = Vec::new();
        for mount in &service.mounts {
            let source = if mount.kind == "volume" {
                Source::Volume(mount.source.clone())
            } else {
                if !input.shared_source {
                    return Err(invalid());
                }
                let root = &report.plan.source;
                let path = root.join(&mount.source);
                crate::reject_aliased_state(&path)?;
                let actual = path.canonicalize().map_err(state_error)?;
                if !actual.starts_with(root) || !actual.is_dir() {
                    return Ok(None);
                }
                Source::Bind(actual)
            };
            let index = share_index(&mut shares, source, mount.read_only);
            mounts.push(ServiceMountSpec {
                source: format!("/mnt/shares/h{index}"),
                target: mount.target.clone(),
                read_only: mount.read_only,
            });
        }
        let http = service
            .healthcheck
            .as_ref()
            .and_then(|h| h.native_http.as_ref());
        if let Some(route) = &service.routing {
            for hostname in &route.hostnames {
                routes.push(Route {
                    project_host: route.project_host.clone(),
                    service: name.clone(),
                    hostname: hostname.clone(),
                    target: route.port,
                });
            }
        }
        let mut env = executable.environment.clone();
        if let Some(values) = compiled.managed_environment.get(name) {
            env.extend(values.iter().map(|(k, v)| format!("{k}={v}")));
        }
        let image = service.image.as_deref().ok_or_else(invalid)?;
        let wait_for_exit = goal.ready == Condition::Completed;
        let health = health_command(executable.health_test.as_deref())?;
        if wait_for_exit && (http.is_some() || health.is_some()) {
            return Ok(None);
        }
        let spec = DirectVmmServiceSpec {
            id: name.clone(),
            image_ref: image.to_owned(),
            requires_build: false,
            privileged: false,
            argv: Vec::new(),
            command: executable.command.clone(),
            entrypoint: executable.entrypoint.clone(),
            env,
            workdir: service.working_dir.clone().unwrap_or_default(),
            user: executable.user.clone(),
            memory_max_mib: service.limits.memory_bytes.map_or(0, |b| (b >> 20) as u32),
            depends_on: goal.dependencies.keys().cloned().collect(),
            ports: forward_ports(service),
            health_exec_argv: health,
            health_timing: health_timing(service.healthcheck.as_ref())?,
            health_http_path: http.map(|probe| match probe.policy {
                Some(crate::provider::http_probe::HttpProbePolicy::Route) => {
                    StackHttpProbe::Route(probe.path.clone())
                }
                None => StackHttpProbe::Health(probe.path.clone()),
            }),
            wait_for_exit,
            stop_signal: service.stop_signal.clone(),
            stop_grace_ms: service
                .stop_grace_period_nanos
                .map(stop_grace_ms)
                .transpose()?,
            init: service.init,
            mounts,
            extra_hosts: Vec::new(),
        };
        // A stock image can supply the entire command. The final classifier
        // runs over the verified image plan in compile_stack_manifest_with_agent.
        if spec.user.as_deref().is_some_and(user_spec_requests_root)
            || spec
                .stop_signal
                .as_deref()
                .is_some_and(|v| canonical_oci_stop_signal(v).is_none())
        {
            return Ok(None);
        }
        validate_service_health_timing(&spec).map_err(|_| timing_error())?;
        services.push(spec);
    }
    if shares.len() > 64 {
        return Ok(None);
    }
    Ok(Some(Prepared {
        builds,
        review: Review::Compose(Box::new(compiled)),
        services,
        shares,
        routes,
        published,
    }))
}

fn stop_grace_ms(nanos: u64) -> Result<u32, CandidateError> {
    // Match the Compose graph's 30s budget. Round a positive fraction up so
    // that a sub-millisecond wait cannot turn into an immediate kill.
    if nanos > 30_000_000_000 {
        return Err(CandidateError::new(
            "graph_budget",
            "A service exceeds the bounded graph profile.",
        ));
    }
    Ok(nanos.div_ceil(1_000_000) as u32)
}

fn state_error(_: std::io::Error) -> CandidateError {
    CandidateError::new(
        "direct_source_changed",
        "A reviewed project source directory is unavailable.",
    )
}

#[cfg(test)]
mod timing_tests {
    use super::*;
    #[test]
    fn stop_grace_keeps_zero_and_bounds_before_rounding() {
        for (ns, ms) in [
            (0, 0),
            (1, 1),
            (1_250_000_001, 1_251),
            (30_000_000_000, 30_000),
        ] {
            assert_eq!(stop_grace_ms(ns).unwrap(), ms);
        }
        for ns in [30_000_000_001, u64::MAX] {
            assert!(stop_grace_ms(ns).is_err());
        }
    }
    #[test]
    fn timed_exec_keeps_the_per_probe_budget_and_start_grace() {
        let mut plan = project::HealthPlan {
            native_http: None,
            disabled: false,
            test: None,
            interval_nanos: Some(1_000_000_000),
            timeout_nanos: Some(13_000_000_000),
            start_period_nanos: None,
            start_interval_nanos: None,
            retries: Some(1),
        };
        let timing = health_timing(Some(&plan)).unwrap().unwrap();
        assert_eq!(timing.interval_ms, Some(1000));
        assert_eq!(timing.timeout_ms, Some(13000));
        assert_eq!(timing.retries, Some(1));
        assert_eq!(timing.start_interval_ms, None);
        assert_eq!(timing.start_period_ms, None);
        plan.start_period_nanos = Some(3_000_000_000);
        plan.start_interval_nanos = Some(150_000_000);
        let timing = health_timing(Some(&plan)).unwrap().unwrap();
        assert_eq!(timing.start_period_ms, Some(3000));
        assert_eq!(timing.start_interval_ms, Some(150));
        plan.timeout_nanos = Some(50_000_001);
        assert!(health_timing(Some(&plan)).is_err());
        plan.disabled = true;
        assert!(health_timing(Some(&plan)).unwrap().is_none());
        assert!(health_timing(None).unwrap().is_none());
    }
}
