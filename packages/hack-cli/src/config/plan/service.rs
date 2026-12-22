//! Compile the exact public selection recorded at startup. Only the names
//! selected by that plan may be resolved from the checked layers.
mod compose;
use super::{metadata, plan_with_metadata};
use crate::{
    config::{
        environment::{clear_journal, layers::Layers, no_legacy},
        resolve,
    },
    inputs::{self, Authored},
    project::Project,
    settings, worktree,
};
use hack_config_compiler::{
    environment::{EnvironmentBinding, PlanResult},
    local::ResolveResult,
};
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf, sync::atomic::AtomicUsize};

pub(crate) enum GraphError {
    Invalid(&'static str),
    Unsupported(&'static str),
}

/// Detect intent on inactive workloads too, before reading layers.
pub(crate) fn needs_file_delivery(doc: &Value) -> bool {
    // Runtime admission inspects the original document. Even empty maps
    // signal intent that normalization may drop.
    doc.get("configs").is_some()
        || doc.get("secrets").is_some()
        || ["services", "jobs"].into_iter().any(|kind| {
            doc[kind].as_object().is_some_and(|members| {
                members.values().any(|workload| {
                    workload["mounts"].as_array().is_some_and(|mounts| {
                        mounts
                            .iter()
                            .any(|m| m.get("config").is_some() || m.get("secret").is_some())
                    })
                })
            })
        })
}

struct Source {
    authored: Authored,
    local: Option<String>,
}

/// Only a selected primary is an input. An index update in the primary
/// checkout must not invalidate an isolated CI or opt-out command.
enum Inheritance {
    Off,
    Standalone,
    Linked(Box<worktree::Checkout>),
}

type Bindings = BTreeMap<String, (String, String, bool)>;
fn bindings(
    plan: &hack_config_compiler::environment::EnvironmentPlan,
    service: &str,
) -> Option<Bindings> {
    let mut result = Bindings::new();
    for (dest, binding) in plan.workloads.get(service)? {
        if let EnvironmentBinding::Managed { key, scope, secret } = binding {
            result.insert(dest.clone(), (key.clone(), scope.clone(), *secret));
        }
    }
    Some(result)
}

pub(crate) struct GraphPlan {
    home: PathBuf,
    inheritance: Inheritance,
    sources: Vec<Source>,
    global_domain: Option<Option<String>>,
    layers: Layers,
    external: Option<String>,
    declared: Vec<String>,
    environment: Box<hack_config_compiler::environment::EnvironmentPlan>,
    pub metadata: Value,
    pub semantic_hash: String,
    pub compose_revision: Option<String>,
    pub compose_routing: Option<Box<hack_config_compiler::routing::RoutingResolution>>,
    pub local_hash: String,
    pub plan: Box<hack_config_compiler::model::Plan>,
    pub route: Option<(hack_runtime_core::project::native::RouteIntent, String)>,
}

impl GraphPlan {
    fn compile(
        project: &Project,
        branch: Option<&str>,
        profiles: &[String],
        explicit_overlay: Option<Option<String>>,
        signal: &AtomicUsize,
        runtime: Option<compose::Runtime<'_>>,
    ) -> Option<Result<Self, GraphError>> {
        if std::env::var_os("HACK_CONFIG_COMPILER_BINARY").is_some() {
            return None;
        }
        let root = &project.root;
        let active_home = settings::activated_cli_home().ok()?;
        let home = active_home.clone().or_else(settings::home)?;
        let selected = resolve::prepare_project(
            project,
            Authored::from_root(root)?,
            signal,
            resolve::Options {
                profiles,
                active_home,
                branch,
                explicit_overlay,
                explicit_domain: None,
            },
        )?;
        let request = selected.request.as_ref()?;

        let ResolveResult::Success {
            local_resolution,
            plan,
            routing_resolution,
            ..
        } = &selected.result
        else {
            return None;
        };
        if needs_file_delivery(&selected.input) {
            runtime?;
            if !compose::file_subset(&selected.input) {
                return Some(Err(GraphError::Unsupported(
                    "Native file delivery requires qualified read-only permission intent and no builds. Values omitted.",
                )));
            }
        }
        // Routing can select a Git-derived branch even when primary-local
        // inheritance is off. In that case only the checkout identity is
        // an input, never the primary's environment files.
        let automatic =
            branch.is_none() && request.routing_probe.is_none() && local_resolution.auto_branch;
        let inheritance = if worktree::enabled() && (local_resolution.inherit_local || automatic) {
            let linked = worktree::linked(root, signal)?;
            if automatic {
                let derived = match &linked {
                    Some(link) => Some(link.branch(root, signal)?),
                    None => None,
                };
                if derived != request.branch {
                    return None;
                }
            }
            match (linked, &selected.primary) {
                (None, None) => Inheritance::Standalone,
                (Some(link), None) if !local_resolution.inherit_local => {
                    Inheritance::Linked(Box::new(link))
                }
                (Some(link), Some(primary)) if &link.primary == primary => {
                    Inheritance::Linked(Box::new(link))
                }
                _ => return None,
            }
        } else {
            if selected.primary.is_some() {
                return None;
            }
            Inheritance::Off
        };
        let global_domain = (request.routing_probe.is_none()
            && (branch.is_none() || plan.routes.is_some() || plan.open.is_some()))
        .then(|| request.global_domain.clone());
        let mut sources = Vec::new();
        for (path, local) in std::iter::once((root, &request.checkout_local))
            .chain(selected.primary.iter().map(|p| (p, &request.primary_local)))
        {
            no_legacy(&path.join(".hack"))?;
            let authored = Authored::from_root(path)?;
            if (path == root && authored.text != request.project) || &authored.local()? != local {
                return None;
            }
            sources.push(Source {
                authored,
                local: local.clone(),
            });
        }
        let (mut metadata, layers) = metadata::acquire(&selected, signal)?;
        if runtime.is_some() && !layers.admits_metadata(&metadata) {
            return Some(Err(GraphError::Invalid(super::INVALID_METADATA)));
        }
        let compose_revision = if let Some(runtime) = runtime {
            runtime(plan, routing_resolution.as_deref(), &mut metadata)?;
            Some(compose::revision(&selected, profiles)?)
        } else {
            None
        };

        let external = layers.external_issue(&metadata)?;
        let declared = metadata.workloads.keys().cloned().collect();
        let public = serde_json::to_value(&metadata).ok()?;
        let PlanResult::Success {
            plan,
            semantic_hash,
            local_resolution,
            environment_plan,
            file_plan,
            routing_resolution,
            ..
        } = plan_with_metadata(selected, profiles, metadata)?
        else {
            return None;
        };
        if !environment_plan.complete || file_plan.as_ref().is_some_and(|files| !files.complete) {
            return Some(Err(GraphError::Invalid(
                "Native execution inputs are invalid or changed; prepare a fresh generation. Values omitted.",
            )));
        }
        let route = routing_resolution
            .as_deref()
            .filter(|routing| routing.branch.as_deref() == branch)
            .and_then(|routing| {
                let intent = hack_runtime_core::project::native::route_intent(&plan, Some(routing))
                    .ok()??;
                let preferred = routing.open_origin.strip_prefix("https://")?.to_owned();
                Some((intent, preferred))
            });
        let result = Self {
            route,
            compose_routing: routing_resolution.filter(|_| compose_revision.is_some()),
            compose_revision,
            home,
            inheritance,
            sources,
            global_domain,
            layers,
            environment: environment_plan,
            external,
            declared,
            metadata: public,
            semantic_hash,
            local_hash: local_resolution.resolution_hash,
            plan,
        };
        result.check(signal)?;
        Some(Ok(result))
    }

    pub(crate) fn for_start(
        project: &Project,
        branch: Option<&str>,
        profiles: &[String],
        overlay: Option<Option<String>>,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let result = Self::compile(project, branch, profiles, overlay, signal, None)?.ok()?;
        #[cfg(direct_authored)]
        if !crate::compose::authored::hooks::direct::qualified(&result) {
            return None;
        }
        if (!cfg!(direct_authored) && result.environment.host.is_some())
            || result.plan.routes.is_some() && result.route.is_none()
        {
            return None;
        }
        for name in result.environment.workloads.keys() {
            bindings(&result.environment, name)?;
        }
        Some(result)
    }
    pub(crate) fn external_issue(&self) -> Option<&str> {
        if self.compose_revision.is_some() || self.private_input() {
            self.external.as_deref()
        } else {
            None
        }
    }
    fn shared_host(&self) -> bool {
        self.environment.host.is_some() && !self.declared.iter().any(|key| key == "host")
    }

    /// Resolve only the managed keys admitted for this exact invocation.
    /// A service literally named "host" never doubles as the host layer.
    fn hook_selection(
        &self,
        hook: &hack_config_compiler::host::HostHook,
    ) -> Option<(&str, Bindings)> {
        use hack_config_compiler::host::HostEnvTarget;
        let report = self.environment.host.as_ref()?.get(&hook.name)?;
        let target = match (&report.env_target, &hook.env_target) {
            (HostEnvTarget::Host {}, HostEnvTarget::Host {}) => "global",
            (HostEnvTarget::Workload { name }, HostEnvTarget::Workload { name: expected })
                if name == expected =>
            {
                name.as_str()
            }
            _ => return None,
        };
        let mut keys = Bindings::new();
        for (dest, binding) in &report.bindings {
            if let EnvironmentBinding::Managed { key, scope, secret } = binding {
                keys.insert(dest.clone(), (key.clone(), scope.clone(), *secret));
            }
        }
        Some((target, keys))
    }

    pub(crate) fn hook_values(
        &self,
        hook: &hack_config_compiler::host::HostHook,
    ) -> Option<BTreeMap<String, String>> {
        let (target, keys) = self.hook_selection(hook)?;
        self.layers
            .selected_values(target, self.shared_host(), &keys)
    }

    /// A saved shutdown may only need the host layer. Do not request or
    /// forward keys for a workload that no shutdown command targets.
    fn down_secrets(&self) -> Option<BTreeMap<String, BTreeMap<String, String>>> {
        let mut targets = BTreeMap::<String, BTreeMap<String, String>>::new();
        let down = &self.plan.host.as_ref()?.down;
        for hook in down.before.iter().chain(&down.after) {
            let (target, keys) = self.hook_selection(hook)?;
            for (key, scope, secret) in keys.into_values() {
                if secret
                    && let Some(prior) = targets
                        .entry(target.to_owned())
                        .or_default()
                        .insert(key, scope.clone())
                    && prior != scope
                {
                    return None;
                }
            }
        }
        Some(targets)
    }

    pub(crate) fn open_down_hooks(&mut self, signal: &AtomicUsize) -> Option<()> {
        self.check(signal)?;
        let shared = self.shared_host();
        let targets = self.down_secrets()?;
        self.layers.unlock_for_hooks(
            &self.sources.first()?.authored.root,
            targets.keys().map(|t| (t.as_str(), shared)),
            signal,
        )
    }

    #[cfg(direct_authored)]
    pub(crate) fn shutdown_batch(
        &self,
        plan: &str,
        signal: &AtomicUsize,
    ) -> Option<crate::config::HookBatch> {
        self.check(signal)?;
        self.layers
            .authored_batch(plan, &self.down_secrets()?, self.shared_host(), signal)
    }

    #[cfg(direct_authored)]
    pub(crate) fn accept_shutdown(
        &mut self,
        plan: &str,
        batch: &crate::config::HookBatch,
        signal: &AtomicUsize,
    ) -> Option<()> {
        self.check(signal)?;
        self.layers.accept_authored(
            &self.sources.first()?.authored.root,
            plan,
            &self.down_secrets()?,
            self.shared_host(),
            batch,
            signal,
        )
    }

    pub(crate) fn open_managed(&mut self, signal: &AtomicUsize) -> Option<()> {
        self.check(signal)?;
        // The Compose owner resolves every declared scope, including the global
        // layer, even when an authored literal shadows a managed entry.
        if self.compose_revision.is_none() && !self.private_input() {
            return Some(());
        }
        if self.external.is_some() {
            return None;
        }
        self.layers.unlock(
            &self.sources.first()?.authored.root,
            self.declared.iter().map(String::as_str),
            self.shared_host(),
            signal,
        )
    }

    pub(crate) fn forget_values(&mut self) {
        self.layers.forget_values()
    }

    pub(crate) fn private_input(&self) -> bool {
        self.environment
            .workloads
            .values()
            .chain(
                self.environment
                    .host
                    .iter()
                    .flat_map(|items| items.values().map(|item| &item.bindings)),
            )
            .any(|bindings| {
                bindings
                    .values()
                    .any(|b| matches!(b, EnvironmentBinding::Managed { .. }))
            })
    }
    pub(crate) fn matches_services(&self, services: &BTreeMap<String, String>) -> bool {
        services.len() == self.environment.workloads.len()
            && services
                .keys()
                .all(|s| self.environment.workloads.contains_key(s))
    }

    /// Selected only after Git has verified both worktrees and their common directory.
    #[cfg(direct_authored)]
    pub(crate) fn primary_root(&self) -> Option<&std::path::Path> {
        self.sources
            .get(1)
            .map(|source| source.authored.root.as_path())
    }

    pub(crate) fn domain(&self) -> Option<&str> {
        self.global_domain.as_ref().and_then(|d| d.as_deref())
    }

    /// Tagged by compiler source key. The runtime applies remaps after it
    /// verifies the startup review. Include empty selections for freshness.
    pub(crate) fn values(&self) -> Option<BTreeMap<String, BTreeMap<String, String>>> {
        self.environment
            .workloads
            .keys()
            .map(|service| {
                let keys = bindings(&self.environment, service)?;
                Some((service.clone(), self.layers.service_values(service, &keys)?))
            })
            .collect()
    }
    pub(crate) fn check(&self, signal: &AtomicUsize) -> Option<()> {
        let root = &self.sources.first()?.authored.root;
        match &self.inheritance {
            Inheritance::Off => (),
            Inheritance::Linked(linked) if linked.unchanged(root, signal) => (),
            Inheritance::Standalone if worktree::linked(root, signal)?.is_none() => (),
            _ => return None,
        }
        if let Some(expected) = &self.global_domain
            && &inputs::global_domain(settings::activated_cli_home().ok()?.as_deref())? != expected
        {
            return None;
        }
        for source in &self.sources {
            let input = &source.authored;
            if !input.unchanged() || input.local()? != source.local {
                return None;
            }
            clear_journal(&self.home, &input.root)?;
            no_legacy(&input.root.join(".hack"))?;
        }
        self.layers.recheck(signal)
    }
}

pub(crate) struct ServicePlan {
    input: GraphPlan,
    service: String,
    bindings: Bindings,
}
impl ServicePlan {
    pub(crate) fn prepare(
        project: &Project,
        branch: Option<&str>,
        profiles: &[String],
        explicit_overlay: Option<Option<String>>,
        service: &str,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let mut input =
            GraphPlan::compile(project, branch, profiles, explicit_overlay, signal, None)?.ok()?;
        let bindings = bindings(&input.environment, service)?;
        if !bindings.is_empty() && input.external.is_none() {
            input.open_managed(signal)?;
        }
        Some(Self {
            input,
            service: service.into(),
            bindings,
        })
    }
    pub(crate) fn check(&self, signal: &AtomicUsize) -> Option<()> {
        self.input.check(signal)
    }
    pub(crate) fn external_issue(&self) -> Option<&str> {
        if self.bindings.is_empty() {
            None
        } else {
            self.input.external.as_deref()
        }
    }
    pub(crate) fn source_values(&self) -> Option<BTreeMap<String, String>> {
        if self.external_issue().is_some() {
            return None;
        }
        self.input
            .layers
            .service_values(&self.service, &self.bindings)
    }

    pub(crate) fn destinations(
        &self,
        values: &BTreeMap<String, String>,
    ) -> Option<BTreeMap<String, String>> {
        // Charge each remap before cloning. The runtime enforces its own
        // encoded size, name, count and content bounds on the final map.
        let mut budget = hack_runtime_core::provider::environment::MAX_ENVIRONMENT_PAYLOAD;
        self.bindings
            .iter()
            .map(|(dest, (key, _, _))| {
                let value = values.get(key)?;
                budget = budget.checked_sub(dest.len() + value.len() + 1)?;
                Some((dest.clone(), value.clone()))
            })
            .collect()
    }
}
