//! Lower an authored project directly from its checked compiler inputs.
//! The private channel carries source keys. Only the compiler can remap them.
use super::{
    Candidate, CandidateError, DirectVmmServiceSpec, Scope, invalid,
    plan::{self, Prepared, Review, Route, Share, Source},
};
use crate::{
    project::{
        execution::Condition,
        native::{ManagedValues, NativeInputs, WorkloadInputs},
    },
    provider::{
        direct_vmm::{
            PortForwardMapping, ServiceHealthTiming, ServiceMountSpec,
            stack_plan::{canonical_oci_stop_signal, validate_service_health_timing},
        },
        graph::native::selection,
        image_build::{Policy, direct},
        native_input,
        setup::oci_builder,
    },
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, Instant},
};

#[derive(Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Overlay {
    #[default]
    Inherit,
    Base,
    Named(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Processes {
    semantic_hash: String,
    names: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    pub plan: String,
    // The frontend supplies only the cache policy. The compiler selects
    // each context, Dockerfile and target from the pinned checkout.
    build_policy: Option<Policy>,
    #[serde(default)]
    finite_hooks: Option<String>,
    #[serde(default)]
    host_processes: Option<Processes>,
    #[serde(default)]
    worktree: selection::DirectLocal,
    profiles: Vec<String>,
    #[serde(default)]
    overlay: Overlay,
    env_metadata: serde_json::Value,
    global_domain: Option<String>,
    publish_route: bool,
    pub https: bool,
    shared_source: bool,
    environment: ManagedValues,
}

/// Stable across run IDs and secret rotations. Private values never enter
/// checkout records. The frontend authenticates selected values separately.
pub fn plan_id(review: &native_input::Review) -> Result<String, CandidateError> {
    let bytes = serde_json::to_vec(&("direct-authored-v1", review.compiler_identity()))
        .map_err(|_| invalid())?;
    Ok(format!("{:x}", crate::Hex(Sha256::digest(bytes))))
}

pub(super) fn compile(
    candidate: &Candidate,
    scope: &Scope,
    input: &Input,
    timeout_ms: u64,
    launch: Option<selection::DirectRun<'_>>,
) -> Result<Option<Prepared>, CandidateError> {
    if !cfg!(feature = "environment-launcher") && !input.environment.is_empty() {
        return Ok(None);
    }
    let options = selection::Options {
        project: &scope.project,
        branch: scope.branch.as_deref(),
        run: &scope.run,
        profiles: &input.profiles,
        explicit_overlay: match &input.overlay {
            Overlay::Inherit => None,
            Overlay::Base => Some(None),
            Overlay::Named(name) => Some(Some(name.clone())),
        },
        metadata: serde_json::from_value(input.env_metadata.clone()).map_err(|_| invalid())?,
        // A read pin is valid for at most five minutes, even if the VM
        // itself has a longer startup budget.
        deadline: Instant::now() + Duration::from_millis(timeout_ms.min(300_000)),
        publish_route: input.publish_route,
        global_domain: input.global_domain.as_deref(),
    };
    let preview = match (&input.finite_hooks, &input.host_processes) {
        (Some(_), Some(_)) => return Err(invalid()),
        (None, Some(host)) => selection::preview_direct_processes(
            candidate,
            options,
            &input.worktree,
            &host.semantic_hash,
            &host.names,
        )?,
        (Some(hash), None) => {
            selection::preview_direct_finite(candidate, options, &input.worktree, hash)?
        }
        (None, None) => selection::preview_direct(candidate, options, &input.worktree)?,
    };
    let review = preview.authored_review();
    review.validate_for_namespace(&scope.namespace)?;
    if plan_id(review)? != input.plan {
        return Err(invalid());
    }
    let (selected, inputs) = preview.compile_direct(candidate, &input.environment, launch)?;
    let Some(builds) = admit_builds(candidate, scope, &inputs, input.build_policy)? else {
        return Ok(None);
    };
    let result = lower(
        &scope.project,
        inputs,
        input.shared_source,
        selected,
        builds,
    )?;
    if let Some(Prepared {
        review: Review::Authored(pin),
        ..
    }) = &result
    {
        pin.assert_fresh(candidate)?;
    }
    Ok(result)
}

fn mount(
    shares: &mut Vec<Share>,
    source: Source,
    target: &str,
    read_only: bool,
) -> Result<ServiceMountSpec, CandidateError> {
    if target == "/"
        || ["/proc", "/sys", "/dev"]
            .iter()
            .any(|p| Path::new(target).starts_with(p))
    {
        return Err(invalid());
    }
    let index = plan::share_index(shares, source, read_only);
    Ok(ServiceMountSpec {
        source: format!("/mnt/shares/h{index}"),
        target: target.into(),
        read_only,
    })
}

fn mounts(
    root: &Path,
    workload: &WorkloadInputs,
    shares: &mut Vec<Share>,
) -> Result<Vec<ServiceMountSpec>, CandidateError> {
    let mut mounts = Vec::new();
    if let Some(source) = &workload.source_mount {
        let path = root.join(&source.source);
        crate::reject_aliased_state(&path)?;
        let actual = path.canonicalize().map_err(|_| invalid())?;
        if !actual.starts_with(root) || !actual.is_dir() {
            return Err(invalid());
        }
        mounts.push(mount(shares, Source::Bind(actual), &source.target, true)?);
    }
    for storage in &workload.mounts {
        mounts.push(mount(
            shares,
            Source::Volume(storage.storage.clone()),
            &storage.target,
            storage.read_only,
        )?);
    }
    Ok(mounts)
}

fn admit_builds(
    candidate: &Candidate,
    scope: &Scope,
    inputs: &NativeInputs,
    policy: Option<Policy>,
) -> Result<Option<direct::Builds>, CandidateError> {
    if inputs.topology.is_some() || inputs.workloads.is_empty() || inputs.workloads.len() > 32 {
        return Ok(None);
    }
    let mut specs = BTreeMap::new();
    let mut images = BTreeSet::new();
    for (name, workload) in &inputs.workloads {
        if let Some(build) = &workload.direct_build {
            specs.insert(
                name.clone(),
                direct::Spec::authored(build, policy.ok_or_else(invalid)?),
            );
        } else {
            images.insert(&workload.image);
        }
    }
    if images.len() + specs.len() > 26 {
        return Ok(None);
    }
    if specs.is_empty() {
        if policy.is_some() {
            return Err(invalid());
        }
        return Ok(Some(direct::Builds::default()));
    }
    if !oci_builder::available(candidate)? {
        return Ok(None);
    }
    direct::Builds::admit(&scope.project, scope.branch.as_deref(), Some(&specs))
}

fn lower(
    root: &Path,
    mut inputs: NativeInputs,
    shared_source: bool,
    selected: selection::Selected,
    builds: direct::Builds,
) -> Result<Option<Prepared>, CandidateError> {
    let mut services = Vec::new();
    let mut routes = Vec::new();
    let mut published = BTreeMap::new();
    let mut shares = Vec::new();
    for (name, goal) in &inputs.graph.services {
        let workload = inputs.workloads.remove(name).ok_or_else(invalid)?;
        let stop_grace_ms = workload
            .shutdown
            .as_ref()
            .and_then(|shutdown| shutdown.grace_ms);
        if workload.image.starts_with("sha256:")
            || name.len() > 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || workload.mounts.len() > 32
            || (!shared_source && workload.source_mount.is_some())
            || stop_grace_ms.is_some_and(|ms| ms > hack_vm_protocol::MAX_CONTAINER_GRACE_MS)
        {
            return Ok(None);
        }
        let mounts = mounts(root, &workload, &mut shares)?;
        let stop_signal = workload
            .shutdown
            .and_then(|s| s.signal)
            .map(|signal| {
                serde_json::to_value(signal)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .ok_or_else(invalid)
            })
            .transpose()?;
        if stop_signal
            .as_deref()
            .is_some_and(|s| canonical_oci_stop_signal(s).is_none())
        {
            return Ok(None);
        }
        let mut ports = Vec::new();
        if let Some(intent) = inputs.route.as_ref().filter(|r| &r.service == name) {
            for host in &intent.routing.hostnames {
                routes.push(Route {
                    project_host: Some(host.clone()),
                    service: name.clone(),
                    hostname: host.clone(),
                    target: intent.routing.port,
                });
            }
            ports.push(PortForwardMapping {
                guest_port: intent.routing.port,
                host_port: 0,
            });
        }
        // The route has a private ephemeral forward, not a public port declaration.
        published.insert(name.clone(), Vec::new());
        let mut env = workload.environment;
        if let Some(values) = inputs.managed_environment.remove(name) {
            for (key, value) in values {
                if env.insert(key, value).is_some() {
                    return Err(invalid());
                }
            }
        }
        let health_exec_argv =
            plan::health_command(workload.readiness.as_ref().map(|r| r.test.as_slice()))?;
        let health_timing = workload.readiness.map(|r| ServiceHealthTiming {
            timeout_ms: Some(u64::from(r.timeout_ms)),
            interval_ms: Some(u64::from(r.interval_ms)),
            retries: Some(r.retries),
            ..ServiceHealthTiming::default()
        });
        let spec = DirectVmmServiceSpec {
            id: name.clone(),
            image_ref: if workload.direct_build.is_some() {
                direct::PLACEHOLDER.to_owned()
            } else {
                workload.image
            },
            requires_build: false,
            privileged: false,
            argv: Vec::new(),
            entrypoint: workload.entrypoint,
            command: workload.command,
            env: env.into_iter().map(|(k, v)| format!("{k}={v}")).collect(),
            workdir: workload.working_directory.unwrap_or_default(),
            user: None,
            memory_max_mib: 0,
            depends_on: goal.dependencies.keys().cloned().collect(),
            ports,
            health_http_path: None,
            health_exec_argv,
            health_timing,
            wait_for_exit: goal.ready == Condition::Completed,
            stop_signal,
            stop_grace_ms,
            init: workload.init.unwrap_or(false),
            mounts,
            // Sibling aliases are optional for older guests. An endpoint
            // needs a usable alias, so require CAP_CONTAINER_CONFIG before
            // starting any service instead of silently dropping its address.
            extra_hosts: workload.service_hosts.into_iter().collect(),
        };
        if validate_service_health_timing(&spec).is_err() {
            return Ok(None);
        }
        services.push(spec);
    }
    if shares.len() > 64 || !inputs.workloads.is_empty() || !inputs.managed_environment.is_empty() {
        return Ok(None);
    }
    Ok(Some(Prepared {
        builds,
        review: Review::Authored(Box::new(selected)),
        services,
        shares,
        routes,
        published,
    }))
}

#[cfg(test)]
mod tests;
