//! Pure native compiler output to dependency IR. No provider, filesystem or receipt effects.
pub mod builds;
use super::execution::{Condition, Graph, Service};
use crate::CandidateError;
use hack_config_compiler::{
    WorkloadKind,
    environment::{EnvironmentBinding, EnvironmentPlan, PlanResult},
    local::LocalResolution,
    model::{
        Access, Command, Dependency, EnvironmentValue, Mount, Plan, Readiness, ServiceCondition,
        Source, SourceMode, Workload, WorktreePolicy,
    },
    process::{Entrypoint, Restart, ShutdownSignal},
    routing::{
        DERIVED_OAUTH_ALIAS, HttpProtocol, OpenPreferenceOrigin, ResolvedHttpRoute,
        RoutingResolution,
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// Caller-selected private values keyed by workload, then the compiler binding's source key.
/// Never serialize, log or hash this map into a public identity.
pub type ManagedValues = BTreeMap<String, BTreeMap<String, String>>;

/// Authored image references the caller resolved, each to the immutable
/// `sha256:` content ID it found or pulled (HACK-3008). The consumer runs
/// content IDs only; a caller that resolved a tag or a `repository@sha256:`
/// digest hands the result over here, and the review binds it (see
/// [`ReviewIdentity::image_pins_hash`]). Never a credential or a registry
/// request: the consumer pulls nothing.
pub type ImagePins = BTreeMap<String, String>;

const MAX_IMAGE_PINS: usize = 256;
const MAX_IMAGE_REFERENCE_BYTES: usize = 512;

/// Compiler metadata request and private delivery remain independent inputs.
pub struct CompileOptions<'a> {
    /// The existing compiler EnvPlanRequest wire: raw authored text, locals and metadata only.
    pub request: &'a [u8],
    pub profiles: &'a [String],
    /// Exactly the source keys selected by managed bindings, after unset/profile selection.
    pub managed_values: &'a ManagedValues,
}

/// Ephemeral adapter output, deliberately without Debug or Serialize.
/// No source ownership, image availability, backend capability or runtime admission is implied.
pub struct NativeInputs {
    pub semantic_hash: String,
    pub environment_policy_hash: String,
    pub local_resolution: LocalResolution,
    pub source: Source,
    pub worktree: WorktreePolicy,
    pub selected_profiles: Vec<String>,
    pub graph: Graph,
    pub workloads: BTreeMap<String, WorkloadInputs>,
    /// Selected persistent/worktree logical storage names; no provider volume identity.
    pub storage: BTreeSet<String>,
    /// Closed authored two-bridge topology. Omission retains the implicit outbound bridge.
    pub topology: Option<NetworkTopology>,
    /// Frontend-owned host intent. Never serialized or lowered to the guest.
    pub host: Option<hack_config_compiler::host::HostConfig>,
    /// Destination keys only; values cannot enter public engine configuration or receipts.
    pub managed_environment: ManagedValues,
    /// The one route a publishing graph owner admitted; see [`RoutePermit`].
    pub route: Option<RouteIntent>,
    /// Set once [`NativeInputs::pin_images`] replaced authored references
    /// with the caller's content IDs; the hash of exactly those pins.
    pub image_pins_hash: Option<String>,
}

/// Compiler-selected logical topology, without physical engine identities.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkTopology {
    /// Logical bridge name to its internal policy.
    pub networks: BTreeMap<String, bool>,
    /// Workload to logical bridge to its compiler-normalized extra DNS aliases.
    pub attachments: BTreeMap<String, BTreeMap<String, Vec<String>>>,
}

/// Public compiler identity only. Managed values and executable text are excluded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewIdentity {
    pub semantic_hash: String,
    pub local_resolution_hash: String,
    pub environment_policy_hash: String,
    pub selected_profiles: Vec<String>,
    /// Present only when the caller pinned authored image references to
    /// content IDs (HACK-3008): the hash of the reference-to-ID map. A review
    /// with other pins, or with none, is a different review, so an owner that
    /// was told one review cannot run another image for the same authored
    /// files. Absent, the identity serializes exactly as it did before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_pins_hash: Option<String>,
}
impl NativeInputs {
    pub fn review_identity(&self) -> ReviewIdentity {
        ReviewIdentity {
            semantic_hash: self.semantic_hash.clone(),
            local_resolution_hash: self.local_resolution.resolution_hash.clone(),
            environment_policy_hash: self.environment_policy_hash.clone(),
            selected_profiles: self.selected_profiles.clone(),
            image_pins_hash: self.image_pins_hash.clone(),
        }
    }
    /// Run each workload whose authored image is a pinned reference from the
    /// caller's content ID, and bind the pins into the review identity.
    ///
    /// Every pin must name the authored image of a selected workload; a pin
    /// that names none is stale or mistaken and refuses. A workload that is
    /// not pinned keeps its authored image, and the consumer still refuses
    /// one that is not a content ID. An empty map changes nothing.
    pub(crate) fn pin_images(&mut self, pins: &ImagePins) -> Result<(), CandidateError> {
        if pins.is_empty() {
            return Ok(());
        }
        if self.image_pins_hash.is_some() || !valid_image_pins(pins) {
            return Err(image_pins_refused());
        }
        let mut used = BTreeSet::new();
        for workload in self.workloads.values_mut() {
            if let Some((reference, id)) = pins.get_key_value(&workload.image) {
                used.insert(reference);
                workload.image = id.clone();
            }
        }
        if used.len() != pins.len() {
            return Err(image_pins_refused());
        }
        let bytes = serde_json::to_vec(pins).map_err(|_| image_pins_refused())?;
        let mut hash = Sha256::new();
        hash.update(b"hack.native-image-pins/v1\0");
        hash.update(bytes);
        self.image_pins_hash = Some(format!("{:x}", crate::Hex(hash.finalize())));
        Ok(())
    }
}

fn image_pins_refused() -> CandidateError {
    CandidateError::new(
        "native_image_pins",
        "Native image pins require one immutable sha256 content ID for each authored image reference of a selected workload, and no other entry; values omitted.",
    )
}
fn content_id(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}
/// A tag or repository-digest reference a caller may pin: bounded, plain
/// reference characters, and never text that reads as a content ID.
fn pinnable_reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_IMAGE_REFERENCE_BYTES
        && !value.starts_with("sha256:")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/@-_".contains(&byte))
}
/// Whether a caller's pins have the closed shape. Which workloads they name
/// is checked when they are applied ([`NativeInputs::pin_images`]).
pub fn valid_image_pins(pins: &ImagePins) -> bool {
    pins.len() <= MAX_IMAGE_PINS
        && pins
            .iter()
            .all(|(reference, id)| pinnable_reference(reference) && content_id(id))
}

fn policy_hash(plan: &Plan, bindings: &EnvironmentPlan) -> Result<String, CandidateError> {
    #[derive(Serialize)]
    struct Policy<'a> {
        directives: BTreeMap<&'a str, &'a BTreeMap<String, EnvironmentValue>>,
        bindings: &'a EnvironmentPlan,
    }
    let policy = Policy {
        directives: plan
            .services
            .iter()
            .chain(plan.jobs.iter())
            .map(|(name, workload)| (name.as_str(), &workload.environment))
            .collect(),
        bindings,
    };
    let bytes = serde_json::to_vec(&policy).map_err(|_| private_refused())?;
    let mut hash = Sha256::new();
    hash.update(b"hack.native-environment-policy/v1\0");
    hash.update(bytes);
    Ok(format!("{:x}", crate::Hex(hash.finalize())))
}

/// Authored process and public environment, not a provider create request or durable plan.
/// Omitted image defaults and explicitly empty entrypoints remain distinguishable.
pub struct WorkloadInputs {
    /// Only the direct adapter can receive an unresolved build. No registry
    /// reference is available until its checked build selects an image.
    pub(crate) direct_build: Option<builds::DirectBuild>,
    pub kind: WorkloadKind,
    pub image: String,
    pub command: Option<Vec<String>>,
    pub entrypoint: Option<Vec<String>>,
    pub init: Option<bool>,
    pub shutdown: Option<Shutdown>,
    pub restart: Option<Restart>,
    pub working_directory: Option<String>,
    pub source_mount: Option<SourceMount>,
    pub environment: BTreeMap<String, String>,
    /// Aliases required by this workload's compiler-selected service URLs.
    pub service_hosts: BTreeSet<String>,
    pub readiness: Option<ExecReadiness>,
    pub mounts: Vec<StorageMount>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageMount {
    pub storage: String,
    pub target: String,
    pub read_only: bool,
}

/// Compiler-normalized source and destination; live sharing is admitted separately.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceMount {
    pub source: String,
    pub target: String,
}

/// Millisecond precision is retained; a future backend must qualify signal/timing delivery.
pub struct Shutdown {
    pub signal: Option<ShutdownSignal>,
    pub grace_ms: Option<u32>,
}

pub struct ExecReadiness {
    /// Same CMD argv contract as the NC03 renderer, without Compose dollar escaping.
    pub test: Vec<String>,
    pub interval_ms: u32,
    pub timeout_ms: u32,
    pub retries: u32,
}

fn refused() -> CandidateError {
    CandidateError::new(
        "native_graph_subset",
        "Native graph adapter requires images, exec readiness and a closed source, storage or two-owned-bridge intent; mixed source/storage/topology, acquisition, other mounts, external networks, routing, endpoints, host effects and automatic restart remain unsupported; values omitted.",
    )
}

/// One HTTP route of a native-format project, in the same reviewed form the
/// Compose-format graph publishes: canonical hostnames and the service's port.
///
/// This is intent only. It claims no slot, publication, readiness or HTTPS
/// lease, and [`compile`] and [`review`] still refuse a project that sets
/// `routes`: only a graph owner that publishes the route admits it (see
/// [`RoutePermit`]), because a start whose host never answers is worse than
/// the refusal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteIntent {
    /// The selected service that serves the route.
    pub service: String,
    pub routing: super::RoutingPlan,
}

/// The second origin of the supported route (HACK-3048): the alias the
/// compiler derives from `oauth.enabled`, or `None` when the route has the
/// project origin only.
///
/// Admitted is exactly what the compiler writes for a derived alias: the
/// resolution names it under `oauth`, selects it as the OAuth alias, and the
/// route carries it under the same name with the same origin. A derived alias
/// equal to the project origin is the same host and adds nothing. Every other
/// alias refuses: one the project authors (`routes.aliases`,
/// `routes.oauth_alias`), an alias in the resolution of a plan that does not
/// enable `oauth`, and a resolution that disagrees with itself. A resolution
/// without a derived alias adds no host, whatever the plan says.
fn derived_alias_origin<'a>(
    plan: &Plan,
    resolution: &'a RoutingResolution,
    resolved: &ResolvedHttpRoute,
) -> Result<Option<&'a str>, CandidateError> {
    let unaliased = resolution.aliases.is_empty()
        && resolution.oauth_alias.is_none()
        && resolved.aliases.is_empty();
    let Some(derived) = resolution.derived_oauth_alias.as_deref() else {
        return if unaliased { Ok(None) } else { Err(refused()) };
    };
    // Bind the alias to the authored plan, not only to the resolution.
    if plan
        .oauth
        .as_ref()
        .is_none_or(|oauth| oauth.enabled != Some(true))
    {
        return Err(refused());
    }
    if derived == resolution.project_origin {
        return if unaliased { Ok(None) } else { Err(refused()) };
    }
    let only_derived = |aliases: &BTreeMap<String, String>| {
        aliases.len() == 1 && aliases.get(DERIVED_OAUTH_ALIAS).map(String::as_str) == Some(derived)
    };
    if resolution.oauth_alias.as_deref() != Some(DERIVED_OAUTH_ALIAS)
        || !only_derived(&resolution.aliases)
        || !only_derived(&resolved.aliases)
    {
        return Err(refused());
    }
    Ok(Some(derived))
}

/// The canonical DNS name of an HTTPS origin on the default port. An origin
/// with a port, path, userinfo, wildcard or IP address is not one, so the
/// publication normalizer refuses it.
fn origin_hostname(origin: &str) -> Result<&str, CandidateError> {
    let host = origin.strip_prefix("https://").ok_or_else(refused)?;
    if crate::provider::publication::normalize_hostname(host)
        .ok()
        .as_deref()
        != Some(host)
    {
        return Err(refused());
    }
    Ok(host)
}

/// Lower the compiler's resolved routing into the route shape the native
/// graph publishes: exactly one `routes.http` entry, on the project hostname,
/// to a plain-HTTP port of a selected service, on an HTTPS origin with the
/// default port. With `oauth.enabled` the route also has the alias origin the
/// compiler derives (HACK-3048). Managed dev origins also publish a service
/// hostname under localhost. Keep all names sorted. See [`derived_alias_origin`].
///
/// A branch instance (HACK-3048) has the same shape on its own hosts: the
/// compiler qualifies the project origin and the derived alias with the
/// branch (`<branch>.<project>.<domain>`, `<branch>.<dev_host>`), and a
/// pinned `routes.origin` stays pinned. The request's branch is the run's
/// own (the selection writes `branch` from the instance it plans), so the
/// hosts never name another instance of the project.
///
/// `Ok(None)` means the project declares no routing at all. Every other shape
/// refuses with `native_graph_subset`: more than one route, another hostname,
/// an authored alias (`routes.aliases`, `routes.oauth_alias`), an `open`
/// preference (authored or worktree-local), an HTTPS upstream, an inactive or
/// job target, or a missing resolution.
///
/// `plan` and `resolution` must come from the same compiler call, as
/// [`review_route`] supplies them. The checks catch a pair that disagrees on
/// the route's name, service, port, protocol, hostname kind or alias, but two
/// plans that differ only in their project origin accept each other's
/// resolution; the caller's review identity binds that. Pure: no provider,
/// DNS or TLS effect.
pub fn route_intent(
    plan: &Plan,
    resolution: Option<&RoutingResolution>,
) -> Result<Option<RouteIntent>, CandidateError> {
    let Some(routes) = &plan.routes else {
        return if plan.open.is_some() || resolution.is_some() {
            Err(refused())
        } else {
            Ok(None)
        };
    };
    let resolution = resolution.ok_or_else(refused)?;
    let (Some((name, authored)), Some((resolved_name, resolved))) =
        (routes.http.iter().next(), resolution.routes.iter().next())
    else {
        return Err(refused());
    };
    if plan.open.is_some()
        || routes.http.len() != 1
        || resolution.routes.len() != 1
        || name != resolved_name
        || !routes.aliases.is_empty()
        || routes.oauth_alias.is_some()
        // A worktree-local `open` preference never reaches `plan.open`.
        || !matches!(
            resolution.open_preference_origin,
            OpenPreferenceOrigin::Default
        )
        // Bind the hostname to the authored plan, not only to the resolution.
        || authored.hostname != "project"
        || !matches!(authored.protocol, HttpProtocol::Http)
        || !matches!(resolved.protocol, HttpProtocol::Http)
        || authored.service != resolved.service
        || authored.port != resolved.port
        || resolved.port == 0
        || !plan.services.contains_key(&resolved.service)
        || resolved.origin != resolution.project_origin
    {
        return Err(refused());
    }
    let alias = derived_alias_origin(plan, resolution, resolved)?;
    // Sorted and distinct, as the publication and the frontend require them.
    let mut hostnames: BTreeSet<String> = [Some(resolved.origin.as_str()), alias]
        .into_iter()
        .flatten()
        .map(|origin| origin_hostname(origin).map(str::to_owned))
        .collect::<Result<_, _>>()?;
    if hostnames.contains("localhost") {
        return Err(refused());
    }
    if let Some(local) =
        super::localhost::alias(&resolved.service, origin_hostname(&resolved.origin)?)
    {
        hostnames.insert(local);
    }
    Ok(Some(RouteIntent {
        service: resolved.service.clone(),
        routing: super::RoutingPlan {
            hostnames: hostnames.into_iter().collect(),
            port: resolved.port,
        },
    }))
}

/// Review the route a native-format request declares, through the owning
/// compiler, without acquiring private values. Planning failures and every
/// unsupported shape refuse; see [`route_intent`].
pub fn review_route(
    request: &[u8],
    profiles: &[String],
) -> Result<Option<RouteIntent>, CandidateError> {
    let PlanResult::Success {
        plan,
        routing_resolution,
        ..
    } = hack_config_compiler::environment::plan(request, profiles)
    else {
        return Err(CandidateError::new(
            "native_graph_compile",
            "Native compiler metadata planning failed; values omitted.",
        ));
    };
    route_intent(&plan, routing_resolution.as_deref())
}

fn private_refused() -> CandidateError {
    CandidateError::new(
        "native_graph_environment",
        "Private values must match the compiler-selected active workload bindings and fit delivery bounds; values omitted.",
    )
}

// Count JSON delivery bytes without producing a serialized copy of private values.
fn json_string_bytes(value: &str) -> usize {
    2 + value
        .chars()
        .map(|character| match character {
            '"' | '\\' | '\u{8}' | '\u{c}' | '\n' | '\r' | '\t' => 2,
            character if character < ' ' => 6,
            character => character.len_utf8(),
        })
        .sum::<usize>()
}

fn milliseconds(value: &str) -> Result<u32, CandidateError> {
    value
        .strip_suffix("ms")
        .and_then(|digits| digits.parse().ok())
        .filter(|value| *value > 0)
        .ok_or_else(refused)
}

fn checked_argv(values: Vec<String>) -> Result<Vec<String>, CandidateError> {
    if values.len() > 4096 || values.iter().map(|value| value.len() + 1).sum::<usize>() > 64 * 1024
    {
        return Err(refused());
    }
    Ok(values)
}

fn command(value: Command) -> Result<Vec<String>, CandidateError> {
    checked_argv(match value {
        Command::Exec { exec } => exec,
        Command::Shell { shell } => vec!["/bin/sh".into(), "-c".into(), shell],
    })
}

fn entrypoint(value: Entrypoint) -> Result<Vec<String>, CandidateError> {
    checked_argv(match value {
        Entrypoint::Exec { exec } => exec,
        Entrypoint::Shell { shell } => vec![
            "/bin/sh".into(),
            "-c".into(),
            shell,
            "hack-native-entrypoint".into(),
        ],
    })
}

fn workload(
    mut value: Workload,
    kind: WorkloadKind,
    direct: bool,
) -> Result<WorkloadInputs, CandidateError> {
    let direct_build = if direct {
        builds::take(&mut value)?
    } else {
        None
    };
    if value.build.is_some()
        || value.pull_policy.is_some()
        || (value.entrypoint.is_some() && value.command.is_none())
        || value
            .restart
            .as_ref()
            .is_some_and(|restart| !matches!(restart, Restart::No {}))
    {
        return Err(refused());
    }
    let mut source_mount = None;
    let mut mounts = Vec::new();
    for mount in value.mounts {
        match mount {
            Mount::Source {
                source,
                target,
                access: Access::ReadOnly,
            } if source_mount.is_none() => {
                source_mount = Some(SourceMount { source, target });
            }
            Mount::Storage {
                storage,
                target,
                access,
            } if !storage.is_empty()
                && storage.len() <= 63
                && storage.bytes().enumerate().all(|(index, byte)| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || (index > 0 && matches!(byte, b'-' | b'_' | b'.'))
                })
                && target != "/" =>
            {
                mounts.push(StorageMount {
                    storage,
                    target,
                    read_only: matches!(access, Access::ReadOnly),
                });
            }
            _ => return Err(refused()),
        }
    }
    if source_mount.is_some() && !mounts.is_empty() {
        return Err(refused());
    }
    let readiness = value
        .readiness
        .map(|check| match check {
            Readiness::Exec {
                command: argv,
                interval,
                timeout,
                retries,
            } => {
                let mut test = vec!["CMD".into()];
                test.extend(command(argv)?);
                Ok(ExecReadiness {
                    test,
                    interval_ms: milliseconds(&interval)?,
                    timeout_ms: milliseconds(&timeout)?,
                    retries,
                })
            }
            _ => Err(refused()),
        })
        .transpose()?;
    let shutdown = value
        .shutdown
        .map(|shutdown| {
            Ok(Shutdown {
                signal: shutdown.signal,
                grace_ms: shutdown.grace.as_deref().map(milliseconds).transpose()?,
            })
        })
        .transpose()?;
    Ok(WorkloadInputs {
        kind,
        image: if direct_build.is_some() {
            String::new()
        } else {
            value.image.ok_or_else(refused)?
        },
        direct_build,
        command: value.command.map(command).transpose()?,
        entrypoint: value.entrypoint.map(entrypoint).transpose()?,
        init: value.init,
        shutdown,
        restart: value.restart,
        working_directory: value.working_directory,
        source_mount,
        environment: BTreeMap::new(),
        service_hosts: BTreeSet::new(),
        readiness,
        mounts,
    })
}

/// Compile through the owning Rust compiler, then lower a bounded typed subset.
/// Managed metadata selection, precedence, remapping, defaults/unset, profiles and
/// diagnostics remain compiler-owned. Neither caller-private values nor a cached JSON
/// plan are sent through the compiler. Errors never disclose authored or private text.
/// Provider entry points do not consume this result; execution/replay remain later gates.
pub fn compile(options: CompileOptions<'_>) -> Result<NativeInputs, CandidateError> {
    crate::timings::measure(crate::timings::Step::PlanCompile, None, |_| {
        compile_inputs(
            options.request,
            options.profiles,
            Some(options.managed_values),
            Consumer::Pool(None),
            None,
        )
    })
}

/// Review the same supported typed subset without acquiring private values.
/// Preparation must recompile with the exact managed selection and compare this identity.
pub fn review(request: &[u8], profiles: &[String]) -> Result<ReviewIdentity, CandidateError> {
    review_inputs(request, profiles).map(|inputs| inputs.review_identity())
}

pub(crate) fn review_inputs(
    request: &[u8],
    profiles: &[String],
) -> Result<NativeInputs, CandidateError> {
    compile_inputs(request, profiles, None, Consumer::Pool(None), None)
}

/// Admits the one supported route shape (see [`route_intent`]) into
/// [`NativeInputs`]. Issued only by a graph owner that publishes the route and
/// reports ready after it, so the ordinary [`compile`] and [`review`] entry
/// points keep refusing every project that sets `routes`. A hook owner is such
/// an owner too (see [`compile_frontend_routed`]).
pub(crate) struct RoutePermit(());
impl RoutePermit {
    pub(crate) fn publishing_owner() -> Self {
        Self(())
    }
}
/// [`compile`] for a graph owner that publishes the project's route.
pub(crate) fn compile_routed(
    options: CompileOptions<'_>,
    permit: &RoutePermit,
) -> Result<NativeInputs, CandidateError> {
    crate::timings::measure(crate::timings::Step::PlanCompile, None, |_| {
        compile_inputs(
            options.request,
            options.profiles,
            Some(options.managed_values),
            Consumer::Pool(None),
            Some(permit),
        )
    })
}
/// [`review_inputs`] for a graph owner that publishes the project's route.
pub(crate) fn review_routed(
    request: &[u8],
    profiles: &[String],
    permit: &RoutePermit,
) -> Result<NativeInputs, CandidateError> {
    compile_inputs(request, profiles, None, Consumer::Pool(None), Some(permit))
}

/// Issued only after the tagged frontend source permit has been verified.
/// Ordinary compile/review entry points cannot admit host effects.
pub(crate) struct FrontendHooks {
    semantic_hash: String,
    processes: Option<Vec<String>>,
}
impl FrontendHooks {
    pub(crate) fn verified(semantic_hash: String) -> Self {
        Self {
            semantic_hash,
            processes: None,
        }
    }
    pub(crate) fn verified_processes(
        semantic_hash: String,
        processes: Option<Vec<String>>,
    ) -> Self {
        Self {
            semantic_hash,
            processes,
        }
    }

    pub(crate) fn direct(semantic: &str, processes: Option<Vec<String>>) -> Self {
        Self {
            semantic_hash: semantic.into(),
            processes,
        }
    }
}
/// The Direct VM installs service aliases in the guest. A pool request
/// cannot use that address space, even with the same set of hooks.
enum Consumer<'a> {
    Pool(Option<&'a FrontendHooks>),
    Direct(Option<&'a FrontendHooks>),
}

/// Pure review passes no managed values. Launch recompiles under the
/// selected lease and the process receipt for this run.
pub(crate) fn direct_inputs(
    request: &[u8],
    profiles: &[String],
    managed: Option<&ManagedValues>,
    hooks: Option<&FrontendHooks>,
    publish: bool,
) -> Result<NativeInputs, CandidateError> {
    let permit = publish.then(RoutePermit::publishing_owner);
    compile_inputs(
        request,
        profiles,
        managed,
        Consumer::Direct(hooks),
        permit.as_ref(),
    )
}

pub(crate) fn compile_frontend(
    options: CompileOptions<'_>,
    hooks: &FrontendHooks,
) -> Result<NativeInputs, CandidateError> {
    compile_inputs(
        options.request,
        options.profiles,
        Some(options.managed_values),
        Consumer::Pool(Some(hooks)),
        None,
    )
}
pub(crate) fn review_frontend(
    request: &[u8],
    profiles: &[String],
    hooks: &FrontendHooks,
) -> Result<NativeInputs, CandidateError> {
    compile_inputs(request, profiles, None, Consumer::Pool(Some(hooks)), None)
}
/// [`compile_frontend`] for a hook owner that also publishes the project's
/// one route (HACK-2947). The hook capability and the route permit are
/// checked independently. A pool process permit cannot publish a route.
pub(crate) fn compile_frontend_routed(
    options: CompileOptions<'_>,
    hooks: &FrontendHooks,
    permit: &RoutePermit,
) -> Result<NativeInputs, CandidateError> {
    compile_inputs(
        options.request,
        options.profiles,
        Some(options.managed_values),
        Consumer::Pool(Some(hooks)),
        Some(permit),
    )
}
/// [`review_frontend`] for a hook owner that also publishes the project's route.
pub(crate) fn review_frontend_routed(
    request: &[u8],
    profiles: &[String],
    hooks: &FrontendHooks,
    permit: &RoutePermit,
) -> Result<NativeInputs, CandidateError> {
    compile_inputs(
        request,
        profiles,
        None,
        Consumer::Pool(Some(hooks)),
        Some(permit),
    )
}

#[cfg(test)]
thread_local! {
    // Count copies, never retain or report private contents. Each test owns its thread.
    static PRIVATE_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn copy_private(value: &str) -> String {
    #[cfg(test)]
    PRIVATE_COPIES.with(|copies| copies.set(copies.get() + 1));
    value.into()
}

fn compile_inputs(
    request: &[u8],
    profiles: &[String],
    managed_values: Option<&ManagedValues>,
    consumer: Consumer<'_>,
    publishing: Option<&RoutePermit>,
) -> Result<NativeInputs, CandidateError> {
    let (frontend, direct) = match consumer {
        Consumer::Pool(hooks) => (hooks, false),
        Consumer::Direct(hooks) => (hooks, true),
    };
    let PlanResult::Success {
        plan,
        semantic_hash,
        local_resolution,
        environment_plan,
        routing_resolution,
        ..
    } = hack_config_compiler::environment::plan(request, profiles)
    else {
        return Err(CandidateError::new(
            "native_graph_compile",
            "Native compiler metadata planning failed; values omitted.",
        ));
    };
    // Presence remains unqualified even when definitions are empty or grants inactive.
    // The owning compiler has enforced its request and authored-document bounds before
    // this raw scan. Inspect original presence before hashes or private copies, because
    // normalization can omit empty definitions and inactive grants.
    if serde_json::from_slice::<serde_json::Value>(request)
        .ok()
        .and_then(|request| {
            request
                .get("project")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .and_then(|source| serde_json::from_str::<serde_json::Value>(&source).ok())
        .is_some_and(|source| source.get("configs").is_some() || source.get("secrets").is_some())
    {
        return Err(refused());
    }
    if !environment_plan.complete || !environment_plan.diagnostics.is_empty() {
        return Err(private_refused());
    }
    let topology = authored_network_intent(request, &plan)?;
    let environment_policy_hash = policy_hash(&plan, &environment_plan)?;
    let source_bearing = plan
        .services
        .values()
        .chain(plan.jobs.values())
        .any(|workload| {
            workload
                .mounts
                .iter()
                .any(|mount| matches!(mount, Mount::Source { .. }))
        });
    if source_bearing
        && (!matches!(&plan.source.mode, SourceMode::HostMounted)
            || (!direct && !plan.storage.is_empty())
            || topology.is_some())
    {
        return Err(refused());
    }
    if topology.is_some() && !plan.storage.is_empty() {
        return Err(refused());
    }
    // The Direct VM owner holds the branch lease through process startup
    // and publishes the guest route after checking the matching run.
    // Direct installs read-only host shares and per-worktree volumes
    // separately. The per-workload check still rejects mixing them on
    // one service. Pool process permits cover none of those resources.
    // Host bindings are local to host commands, never guest endpoints.
    let host_lifecycle = frontend
        .is_some_and(|owner| owner.processes.is_some() || (direct && plan.host_bindings.is_some()));
    let route = match publishing {
        Some(_) => route_intent(&plan, routing_resolution.as_deref())?,
        None => None,
    };
    if plan.source.root != "."
        || !plan.configs.is_empty()
        || !plan.secrets.is_empty()
        || plan.routes.is_some() != route.is_some()
        || plan.open.is_some()
        || (plan.host_bindings.is_some() && !host_lifecycle)
        || (plan.host.is_some() && frontend.is_none())
    {
        return Err(refused());
    }
    if let Some(frontend) = frontend {
        if frontend.semantic_hash != semantic_hash
            || plan
                .host
                .as_ref()
                .is_none_or(|host| match &frontend.processes {
                    None => !host.processes.is_empty(),
                    Some(names) => {
                        host.processes.keys().collect::<Vec<_>>()
                            != names.iter().collect::<Vec<_>>()
                    }
                })
            || (host_lifecycle
                && (topology.is_some()
                    || (!direct && (source_bearing || !plan.storage.is_empty()))
                    || (publishing.is_some() && (!direct || route.is_none()))))
            || environment_plan
                .host
                .iter()
                .flat_map(|hosts| hosts.values())
                .any(|hook| {
                    hook.bindings.values().any(|binding| match binding {
                        EnvironmentBinding::Endpoint { reference, target } => {
                            !host_lifecycle || !host_endpoint(reference, target)
                        }
                        _ => false,
                    })
                })
        {
            return Err(refused());
        }
    }
    if plan.services.len() + plan.jobs.len() > 32 {
        return Err(refused());
    }
    let mut graph = BTreeMap::new();
    let services = direct.then(|| plan.services.keys().cloned().collect::<Vec<_>>());
    let mut workloads = BTreeMap::new();
    // Validate every fallible workload/binding/graph condition before copying any
    // private value. A later refusal must not leave partially accumulated copies.
    for (kind, selected) in [
        (WorkloadKind::Service, plan.services),
        (WorkloadKind::Job, plan.jobs),
    ] {
        for (name, value) in selected {
            let dependencies = value
                .depends_on
                .iter()
                .map(|dependency| {
                    let condition = match dependency {
                        Dependency::Service {
                            condition: ServiceCondition::Started,
                            ..
                        } => Condition::Started,
                        Dependency::Service {
                            condition: ServiceCondition::Ready,
                            ..
                        } => Condition::Healthy,
                        Dependency::Job { .. } => Condition::Completed,
                    };
                    (dependency.name().to_owned(), condition)
                })
                .collect();
            let ready = match kind {
                WorkloadKind::Job => Condition::Completed,
                WorkloadKind::Service if value.readiness.is_some() => Condition::Healthy,
                WorkloadKind::Service => Condition::Started,
            };
            let mut inputs = workload(value, kind.clone(), direct)?;
            let bindings = environment_plan
                .workloads
                .get(&name)
                .ok_or_else(private_refused)?;
            let private = managed_values.and_then(|values| values.get(&name));
            let mut source_keys = BTreeSet::new();
            let mut managed_count = 0;
            let mut private_bytes = 2;
            for (destination, binding) in bindings {
                match binding {
                    EnvironmentBinding::Managed { key, .. } => {
                        source_keys.insert(key);
                        managed_count += 1;
                        if managed_count > 256 {
                            return Err(private_refused());
                        }
                        if managed_values.is_none() {
                            continue;
                        }
                        let value = private
                            .and_then(|values| values.get(key))
                            .ok_or_else(private_refused)?;
                        if value.len() > 32 * 1024 || value.contains('\0') {
                            return Err(private_refused());
                        }
                        private_bytes += destination.len()
                            + 3
                            + json_string_bytes(value)
                            + usize::from(managed_count > 1);
                        if private_bytes > 32 * 1024 {
                            return Err(private_refused());
                        }
                    }
                    // Generated runtime metadata is public plan data, never private delivery.
                    EnvironmentBinding::Literal { value }
                    | EnvironmentBinding::Default { value }
                    | EnvironmentBinding::Runtime { value } => {
                        inputs
                            .environment
                            .insert(destination.clone(), value.clone());
                    }
                    EnvironmentBinding::Endpoint { target, .. } => {
                        let names = services.as_deref().ok_or_else(refused)?;
                        let (alias, url) = service_url(target, names)?;
                        inputs.service_hosts.insert(alias);
                        inputs.environment.insert(destination.clone(), url);
                    }
                }
            }
            if private.is_some_and(|values| values.keys().collect::<BTreeSet<_>>() != source_keys) {
                return Err(private_refused());
            }
            graph.insert(
                name.clone(),
                Service {
                    dependencies,
                    ready,
                },
            );
            workloads.insert(name, inputs);
        }
    }
    if managed_values.is_some_and(|values| values.keys().any(|name| !workloads.contains_key(name)))
    {
        return Err(private_refused());
    }
    let graph = Graph::from_services(graph)?;
    let storage = workloads
        .values()
        .flat_map(|workload| workload.mounts.iter().map(|mount| mount.storage.clone()))
        .collect();
    // No ordinary error path remains after the first copy. The borrowed source
    // map and owning compiler bindings cannot change between validation and copy.
    let mut managed_environment = BTreeMap::new();
    if let Some(selected) = managed_values {
        for name in workloads.keys() {
            let destinations: BTreeMap<_, _> = environment_plan.workloads[name]
                .iter()
                .filter_map(|(destination, binding)| match binding {
                    EnvironmentBinding::Managed { key, .. } => {
                        Some((destination.clone(), copy_private(&selected[name][key])))
                    }
                    _ => None,
                })
                .collect();
            if !destinations.is_empty() {
                managed_environment.insert(name.clone(), destinations);
            }
        }
    }
    Ok(NativeInputs {
        semantic_hash,
        environment_policy_hash,
        local_resolution,
        source: plan.source,
        worktree: plan.worktree,
        selected_profiles: plan.selected_profiles,
        graph,
        workloads,
        storage,
        topology,
        host: plan.host,
        managed_environment,
        route,
        image_pins_hash: None,
    })
}

/// Only the selected service names are installed as loopback aliases by
/// the Direct guest. A numeric URL host may be parsed as an IP literal.
fn service_url(
    target: &hack_config_compiler::endpoint::EndpointTarget,
    services: &[String],
) -> Result<(String, String), CandidateError> {
    use hack_config_compiler::endpoint::{EndpointProtocol, EndpointTarget};
    let EndpointTarget::Service {
        name,
        port,
        protocol,
    } = target
    else {
        return Err(refused());
    };
    let scheme = match protocol {
        EndpointProtocol::Http => "http",
        EndpointProtocol::Https => "https",
        EndpointProtocol::Tcp => return Err(refused()),
    };
    if *port == 0
        || !hack_vm_protocol::is_valid_container_host(name)
        || name.contains('.')
        || name.eq_ignore_ascii_case("localhost")
        || name.bytes().all(|c| c.is_ascii_digit())
        || (name.get(..2).is_some_and(|s| s.eq_ignore_ascii_case("0x"))
            && name[2..].bytes().all(|c| c.is_ascii_hexdigit()))
        || !services.contains(name)
        || services
            .iter()
            .any(|other| other != name && other.eq_ignore_ascii_case(name))
    {
        return Err(refused());
    }
    Ok((name.clone(), format!("{scheme}://{name}:{port}")))
}

fn host_endpoint(
    reference: &hack_config_compiler::endpoint::EndpointReference,
    target: &hack_config_compiler::endpoint::EndpointTarget,
) -> bool {
    use hack_config_compiler::endpoint::{
        EndpointContext, EndpointProtocol, EndpointReference, EndpointTarget,
    };
    matches!(reference, EndpointReference::HostBinding { .. })
        && matches!(
            target,
            EndpointTarget::Host {
                context: EndpointContext::Host,
                protocol: EndpointProtocol::Http | EndpointProtocol::Https,
                ..
            } | EndpointTarget::External {
                protocol: EndpointProtocol::Http | EndpointProtocol::Https,
                ..
            }
        )
}

/// The compiler can admit topology before this execution adapter qualifies it.
/// Inspect authored presence after owning compiler validation so empty declarations
/// and inactive attachments cannot disappear through normalization/profile pruning.
fn authored_network_intent(
    request: &[u8],
    plan: &Plan,
) -> Result<Option<NetworkTopology>, CandidateError> {
    let envelope: serde_json::Value = serde_json::from_slice(request).map_err(|_| refused())?;
    let authored = envelope["project"].as_str().ok_or_else(refused)?;
    let project: serde_json::Value = serde_json::from_str(authored).map_err(|_| refused())?;
    let object = project.as_object().ok_or_else(refused)?;
    let authored = object.contains_key("networks")
        || ["services", "jobs"].into_iter().any(|field| {
            object
                .get(field)
                .and_then(serde_json::Value::as_object)
                .is_some_and(|workloads| {
                    workloads.values().any(|workload| {
                        workload
                            .as_object()
                            .is_some_and(|workload| workload.contains_key("networks"))
                    })
                })
        });
    if !authored {
        return Ok(None);
    }
    let networks = plan.networks.as_ref().ok_or_else(refused)?;
    if networks.len() != 2
        || networks.values().filter(|network| network.internal).count() != 1
        || object
            .get("networks")
            .and_then(serde_json::Value::as_object)
            .is_none_or(|raw| {
                raw.len() != 2 || raw.keys().collect::<BTreeSet<_>>() != networks.keys().collect()
            })
    {
        return Err(refused());
    }
    let mut attachments = BTreeMap::new();
    let mut used = BTreeSet::new();
    for field in ["services", "jobs"] {
        if let Some(authored_workloads) = object.get(field).and_then(serde_json::Value::as_object) {
            for workload in authored_workloads.values() {
                let selected = workload
                    .get("networks")
                    .and_then(serde_json::Value::as_object)
                    .ok_or_else(refused)?;
                if selected.is_empty() || selected.keys().any(|key| !networks.contains_key(key)) {
                    return Err(refused());
                }
            }
        }
    }
    for (name, workload) in plan.services.iter().chain(plan.jobs.iter()) {
        let selected = workload.networks.as_ref().ok_or_else(refused)?;
        if selected.is_empty() || selected.keys().any(|key| !networks.contains_key(key)) {
            return Err(refused());
        }
        for key in selected.keys() {
            used.insert(key.clone());
        }
        attachments.insert(
            name.clone(),
            selected
                .iter()
                .map(|(key, attachment)| (key.clone(), attachment.aliases.clone()))
                .collect(),
        );
    }
    if used.into_iter().ne(networks.keys().cloned()) {
        return Err(refused());
    }
    Ok(Some(NetworkTopology {
        networks: networks
            .iter()
            .map(|(name, network)| (name.clone(), network.internal))
            .collect(),
        attachments,
    }))
}

#[cfg(test)]
mod tests;
