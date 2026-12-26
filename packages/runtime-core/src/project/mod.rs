//! WU03 Compose review and metadata-only enrollment. These plans cannot execute services.
mod adapter;
pub mod capabilities;
pub use adapter::{NormalizedComposeOptions, plan_normalized};
mod compose;
pub(crate) use compose::{ANONYMOUS_PREFIX, inert_metadata_label};
mod enrollment;
pub mod execution;
mod generated;
mod hostname_change;
pub mod inputs;
pub mod live_source;
pub mod localhost;
#[cfg(feature = "native-config-plan")]
pub mod native;
pub(crate) mod private_files;
pub mod registry;
pub mod snapshot;
pub(crate) mod source;
pub mod source_budget;
pub mod watcher;
pub(crate) mod yaml;

use crate::{Candidate, CandidateError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub use enrollment::{EnrollmentReceipt, enroll, status, status_with_branch};
pub(crate) use source::resolve as resolve_source;
pub use source::{SourceEntry, SourceSelection};

/// Use the same normalization and case folding for CLI path exclusions
/// and the runtime's project source inventory.
pub fn source_name_key(name: &str) -> String {
    source::folded_name(name)
}

/// Filename used for project environment key metadata. Reading the name
/// consults only the embedded private-file policy and never opens a key.
pub fn env_key_filename() -> &'static str {
    &private_files::POLICY.env_key
}

/// Patterns local to a project's Hack directory, in managed-block order.
/// The CLI anchors them in Git's info/exclude for the selected checkout.
pub fn project_ignore_patterns() -> impl Iterator<Item = String> {
    let policy = &private_files::POLICY;
    policy
        .generated_state_dirs
        .iter()
        .map(|dir| format!("{dir}/"))
        .chain(policy.hack_dir_ignore.iter().cloned())
}

pub struct PlanOptions<'a> {
    pub project: &'a Path,
    pub branch: Option<&'a str>,
    pub compose_file: &'a Path,
    pub profiles: &'a [String],
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Diagnostic {
    pub severity: String,
    pub code: String,
    pub field: String,
    pub message: String,
}
impl Diagnostic {
    pub fn error(code: &str, field: &str, message: &str) -> Self {
        Self {
            severity: "error".into(),
            code: code.into(),
            field: field.into(),
            message: message.into(),
        }
    }
    pub fn warning(code: &str, field: &str, message: &str) -> Self {
        Self {
            severity: "warning".into(),
            code: code.into(),
            field: field.into(),
            message: message.into(),
        }
    }
}
fn problem(code: &'static str, message: impl Into<crate::ErrorMessage>) -> CandidateError {
    CandidateError::new(code, message)
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct RedactedText {
    pub environment_references: Vec<String>,
    pub literal_redacted: bool,
}
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct CommandPlan {
    pub form: String,
    pub arguments: Vec<RedactedText>,
    pub review_field: String,
}
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct BuildPlan {
    pub context: String,
    pub dockerfile: String,
    pub target: Option<String>,
    pub arguments: BTreeMap<String, RedactedText>,
    pub context_policy: String,
}
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct MountPlan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
    pub kind: String,
    pub source: String,
    pub target: String,
    pub read_only: bool,
    pub source_policy: String,
}
/// Canonical bounded directory selection within an owned named volume.
pub(crate) fn valid_volume_subpath(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && !value.chars().any(char::is_control)
        && !value.contains('\\')
        && !value.contains('$')
        && value.split('/').count() <= 16
        && value
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct PortPlan {
    pub target: u16,
    pub published: Option<u16>,
    pub protocol: String,
    pub declared_host_ip: String,
    pub proposed_host_ip: String,
    /// Variable name whose literal default supplied `published`; never a value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_reference: Option<String>,
    /// Variable name whose literal default supplied the host IP; never a value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_ip_reference: Option<String>,
}
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct DependencyPlan {
    pub condition: String,
    /// Compose `required: false`: an optional edge whose inactive target is
    /// dropped before execution. An active target is still waited for and its
    /// condition enforced (fail closed). Omitted when true so existing plan IDs hold.
    #[serde(default = "required_dependency", skip_serializing_if = "is_required")]
    pub required: bool,
}
fn required_dependency() -> bool {
    true
}
fn is_required(required: &bool) -> bool {
    *required
}
/// Compose `stdin_open`/`tty` intent. Native services never attach host input
/// and never allocate a pseudo-terminal; only an open, unattached stdin is kept.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InteractivePlan {
    pub stdin_open: bool,
    pub tty: bool,
}
/// The health check cadence native emits when a service declares a check but not when to
/// run it during startup (HACK-2443). The engine runs the first check one `interval` after the
/// container starts, 30 s when that is undeclared, unless a start interval applies; native
/// asks for a check every [`DEFAULT_START_INTERVAL_NANOS`] during the first
/// [`DEFAULT_START_PERIOD_NANOS`] instead. The first success ends the start period. A failure
/// inside it is not counted, as the engine defines a start period.
pub const DEFAULT_START_INTERVAL_NANOS: u64 = 50_000_000;
/// See [`DEFAULT_START_INTERVAL_NANOS`].
pub const DEFAULT_START_PERIOD_NANOS: u64 = 60_000_000_000;

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct HealthPlan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_http: Option<crate::provider::http_probe::HttpProbe>,
    pub disabled: bool,
    pub test: Option<CommandPlan>,
    pub interval_nanos: Option<u64>,
    pub timeout_nanos: Option<u64>,
    pub start_period_nanos: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_interval_nanos: Option<u64>,
    pub retries: Option<u32>,
}
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct LimitsPlan {
    pub cpus: Option<f64>,
    pub memory_bytes: Option<u64>,
    pub pids: Option<u32>,
    pub shared_memory_bytes: Option<u64>,
}
/// Reviewed alias requirements; literal values remain omitted from persisted plans.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct ExtraHostPlan {
    pub hostname: RedactedText,
    pub target: RedactedText,
}

/// Find the delimiter of a Compose extra_hosts list entry. A colon in an
/// interpolation word is part of the name until its closing brace.
pub fn split_extra_host(text: &str) -> Option<(&str, &str)> {
    let mut depth = 0usize;
    for (offset, c) in text.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ':' | '=' if depth == 0 => return Some((&text[..offset], &text[offset + 1..])),
            _ => {}
        }
    }
    None
}

/// Parse declarations without interpolation or ambient host resolution.
fn extra_host_entries(
    value: Option<&serde_json::Value>,
) -> Result<Vec<(String, String)>, CandidateError> {
    use serde_json::Value;
    let invalid = || {
        problem(
            "invalid_extra_hosts",
            "Extra hosts require at most 32 unique DNS aliases targeting explicit host-gateway bindings.",
        )
    };
    let pairs: Vec<(String, String)> = match value {
        None => vec![],
        Some(Value::Object(values)) if values.len() <= 32 => values
            .iter()
            .map(|(name, value)| {
                value
                    .as_str()
                    .map(|target| (name.clone(), target.to_owned()))
                    .ok_or_else(invalid)
            })
            .collect::<Result<_, _>>()?,
        Some(Value::Array(values)) if values.len() <= 32 => values
            .iter()
            .map(|value| {
                let text = value.as_str().ok_or_else(invalid)?;
                let (name, target) = split_extra_host(text).ok_or_else(invalid)?;
                Ok((name.to_owned(), target.to_owned()))
            })
            .collect::<Result<_, CandidateError>>()?,
        _ => return Err(invalid()),
    };
    let mut names = std::collections::BTreeSet::new();
    for (name, target) in &pairs {
        if name.is_empty() || target.is_empty() || name.contains('\0') || target.contains('\0') {
            return Err(invalid());
        }
        let canonical = if name.contains('$') {
            name.clone()
        } else {
            crate::provider::publication::normalize_hostname(name).map_err(|_| invalid())?
        };
        if !names.insert(canonical) || (!target.contains('$') && target != "host-gateway") {
            return Err(invalid());
        }
    }
    Ok(pairs)
}

/// Public declaration only; runtime must securely fingerprint files and bind a shared cache.
/// Explicit lockfiles must all exist; default candidates require at least one present file.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DependencyCachePlan {
    pub volume: String,
    pub lockfiles: Vec<String>,
    pub lockfiles_explicit: bool,
    pub runtime_files: Vec<String>,
    pub bootstrap: bool,
}
/// Public local HTTPS declarations; publication still requires a healthy owned endpoint.
#[derive(Debug, Serialize, Deserialize, Clone, Eq)]
#[serde(deny_unknown_fields)]
pub struct RoutingPlan {
    /// A qualified project origin already present in, or immediately below,
    /// a declared site. Older plans omit this disambiguation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_host: Option<String>,
    pub hostnames: Vec<String>,
    pub port: u16,
}

// Resource replay compares the mandatory sites and target. Discovery
// metadata is derived from those sites and the already bound Compose bytes.
// Older receipts without it must still match their original execution.
impl PartialEq for RoutingPlan {
    fn eq(&self, other: &Self) -> bool {
        self.hostnames == other.hostnames && self.port == other.port
    }
}

/// Only graph journals need the extra hint. Keep service plan fingerprints,
/// live-source contracts and public review output byte-compatible.
fn reviewed_routing<S: serde::Serializer>(
    route: &Option<RoutingPlan>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut reviewed = route.clone();
    if let Some(route) = &mut reviewed {
        route.project_host = None;
    }
    reviewed.serialize(serializer)
}

/// A service's reviewed `x-hack-amd64-emulation` policy. The value is part of the plan, so
/// the two modes are distinct reviewed plans and retained images can be bound to one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Amd64Emulation {
    /// Linux arm64 when the image publishes it, otherwise `linux/amd64` under translation.
    #[serde(rename = "prefer-native")]
    PreferNative,
    /// `linux/amd64` under translation, even when the image also publishes arm64.
    #[serde(rename = "amd64")]
    Amd64,
}

/// Most extra DNS names one service may own on one network, including the
/// Compose container name when the project name is bound.
pub const MAX_NETWORK_ALIASES: usize = 8;

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct ServicePlan {
    pub image: Option<String>,
    pub build: Option<BuildPlan>,
    pub command: Option<CommandPlan>,
    pub entrypoint: Option<CommandPlan>,
    pub profiles: Vec<String>,
    pub active: bool,
    pub dependencies: BTreeMap<String, DependencyPlan>,
    pub mounts: Vec<MountPlan>,
    pub environment: BTreeMap<String, RedactedText>,
    /// Explicit names removed from image defaults, separate from private bindings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environment_unsets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_hosts: Vec<ExtraHostPlan>,
    pub environment_files: Vec<String>,
    pub environment_precedence: String,
    pub healthcheck: Option<HealthPlan>,
    pub ports: Vec<PortPlan>,
    pub exposed_ports: Vec<String>,
    pub networks: Vec<String>,
    /// Extra DNS names per attached network, normalized and sorted. The service
    /// name is always an alias and is never listed here. Absent when empty so
    /// plans without aliases keep their identity.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub network_aliases: BTreeMap<String, Vec<String>>,
    pub network_mode: String,
    pub limits: LimitsPlan,
    pub read_only: bool,
    pub init: bool,
    pub restart: String,
    pub working_dir: Option<String>,
    pub user: Option<RedactedText>,
    pub platform: Option<String>,
    /// Explicit `x-hack-amd64-emulation` opt-in and its reviewed platform policy: this
    /// service may run a `linux/amd64` image under the pool's Rosetta 2 translation, and may
    /// declare `platform: linux/amd64`. Without it only Linux arm64 is admitted. It never
    /// applies to a declared arm64 platform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amd64_emulation: Option<Amd64Emulation>,
    pub labels: BTreeMap<String, RedactedText>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "reviewed_routing"
    )]
    pub routing: Option<RoutingPlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependency_cache: Option<DependencyCachePlan>,
    /// The service declared Hack's exact `hack.service.one-shot: "true"` role
    /// marker: it must finish successfully, so its readiness goal is completion.
    /// Omitted when false, so plans without the marker keep their identity.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub one_shot: bool,
    /// Exactly `caddy` hostnames plus `caddy.tls: internal`, with no upstream:
    /// a declaration that carries no traffic, so no route, hostname claim or relay.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inert_route_labels: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interactive: Option<InteractivePlan>,
    pub logging: Option<LoggingPlan>,
    pub stop_grace_period_nanos: Option<u64>,
    pub stop_signal: Option<String>,
    /// Reviewed `cap_add`/`cap_drop` adjustments to the engine default capability set.
    /// Omitted when the service declares neither, so existing plan identities hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<CapabilityPlan>,
}
/// Normalized Compose capability adjustments (`CAP_` names, or `ALL` in `drop`).
/// Lowering applies Docker's precedence; see [`capabilities::effective`].
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CapabilityPlan {
    pub add: Vec<String>,
    pub drop: Vec<String>,
}
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct LoggingPlan {
    pub driver: String,
    pub options: BTreeMap<String, RedactedText>,
}
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct NetworkPlan {
    pub driver: String,
    pub internal: bool,
}
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct VolumePlan {
    pub driver: String,
    pub ownership: String,
    /// Volume-relative directories the project explicitly declared regenerable
    /// (`x-hack-disposable-cache`). Declaration grants no automatic effect; it is
    /// the only path set an explicit, single-target quarantine may select.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disposable_caches: Vec<String>,
}
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct PlanData {
    pub schema_version: u32,
    pub kind: String,
    pub candidate_root: PathBuf,
    pub source: PathBuf,
    pub namespace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub compose_file: String,
    pub compose_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_compose_sha256: Option<String>,
    /// Hash of both reviewed raw documents with only literal route hostnames masked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname_change_sha256: Option<String>,
    pub active_profiles: Vec<String>,
    /// Compose project name bound to `COMPOSE_PROJECT_NAME` interpolation and to
    /// `<name>-<service>-1` container DNS aliases. Recorded only when a service
    /// references the variable and the document declares a top-level `name`,
    /// so other plans keep their identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose_project_name: Option<String>,
    pub services: BTreeMap<String, ServicePlan>,
    pub networks: BTreeMap<String, NetworkPlan>,
    pub volumes: BTreeMap<String, VolumePlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<registry::RegistryTemplate>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub generated_files: BTreeMap<String, String>,
    /// Original env-file exclusions retained when normalization removes declarations.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub original_environment_files: std::collections::BTreeSet<String>,
    pub source_selection: SourceSelection,
    /// Configured content capture limit (`native.sourceLimitMiB` in the project's
    /// `.hack/hack.config.json`). An admission threshold, not reviewed content: it is
    /// excluded from plan identity, and absent means the 128 MiB default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_limit_bytes: Option<u64>,
    pub diagnostics: Vec<Diagnostic>,
    pub enrollment_compatible: bool,
    pub runtime_execution_supported: bool,
    pub planned_effects: Vec<String>,
    pub execution_gates: Vec<String>,
}
#[derive(Debug, Serialize)]
pub struct EnrollmentDiff {
    pub state: String,
    pub prior_plan_id: Option<String>,
    pub added_services: Vec<String>,
    pub removed_services: Vec<String>,
    pub compose_changed: bool,
    pub source_selection_changed: bool,
}
#[derive(Debug, Serialize)]
pub struct PlanReport {
    pub plan_id: String,
    pub plan: PlanData,
    pub enrollment_diff: EnrollmentDiff,
    /// Read-only execution admission, outside plan identity and enrollment policy.
    pub start_refusals: Vec<CandidateError>,
    /// Default file-review goals, outside identity; parity-tested against CLI start.
    #[serde(skip_serializing)]
    pub start_readiness: BTreeMap<String, execution::Condition>,
}

/// Maximum declared Compose services, including inactive profiles and review context.
pub const MAX_COMPOSE_SERVICES: usize = 64;

/// Apply names-only delivery context without changing the plan or its identity.
pub fn review_start_delivery(
    report: &mut PlanReport,
    services: &[String],
) -> Result<(), CandidateError> {
    if services.len() > report.plan.services.len()
        || services
            .iter()
            .any(|name| !report.plan.services.contains_key(name))
    {
        return Err(problem(
            "invalid_start_review_context",
            "Start review context requires known service names; values omitted.",
        ));
    }
    report.start_refusals = crate::provider::graph::compose_start_refusals(
        &report.plan,
        &report.start_readiness,
        &services.iter().cloned().collect(),
    );
    Ok(())
}

pub(crate) fn identity(plan: &PlanData) -> Result<String, CandidateError> {
    // This additive proof is derived afresh from the exact original/normalized
    // bytes already bound below. It must not reidentify unchanged legacy graphs.
    let mut identity_plan = plan.clone();
    identity_plan.hostname_change_sha256 = None;
    // Changing the capture limit must not reidentify an unchanged graph.
    identity_plan.source_limit_bytes = None;
    let bytes = serde_json::to_vec(&identity_plan)
        .map_err(|_| problem("serialization_failed", "Cannot encode review plan."))?;
    if bytes.len() > 3 * 1024 * 1024 {
        return Err(problem("plan_budget", "Review plan exceeds 3 MiB."));
    }
    Ok(format!("{:x}", crate::Hex(Sha256::digest(bytes))))
}

pub fn plan(candidate: &Candidate, options: PlanOptions<'_>) -> Result<PlanReport, CandidateError> {
    plan_input(candidate, options, None)
}

fn plan_input(
    candidate: &Candidate,
    options: PlanOptions<'_>,
    normalized: Option<adapter::Input<'_>>,
) -> Result<PlanReport, CandidateError> {
    if options.profiles.len() > 64 {
        return Err(problem(
            "profile_budget",
            "At most 64 profiles can be selected.",
        ));
    }
    let preview = candidate.plan_with_branch(options.project, options.branch)?;
    let source = &preview.source;
    let file_text = options
        .compose_file
        .to_str()
        .ok_or_else(|| problem("invalid_compose_path", "Compose path must be valid UTF-8."))?;
    let path = source::resolve(source, source, file_text, false)?;
    let original = source::read_compose(&path)?;
    let bytes = if let Some(ref input) = normalized {
        input.verify(&preview.namespace, &original)?;
        input.bytes
    } else {
        &original
    };
    let value = yaml::parse(bytes)?;
    let mut profiles = options.profiles.to_vec();
    profiles.sort();
    profiles.dedup();
    for profile in &profiles {
        compose::identifier(profile)?;
    }
    let relative = path
        .strip_prefix(source)
        .expect("source path checked")
        .to_string_lossy()
        .into_owned();
    let mut data = compose::compile(
        candidate,
        source,
        path.parent().expect("compose parent"),
        &relative,
        bytes,
        &profiles,
        value,
    )?;
    data.namespace = preview.namespace;
    data.branch = options.branch.map(str::to_owned);
    data.hostname_change_sha256 = hostname_change::fingerprint(&original, bytes);
    let mut environment_files = data
        .services
        .values()
        .flat_map(|service| service.environment_files.iter().cloned())
        .collect::<std::collections::BTreeSet<_>>();
    let original_doc = (bytes != original.as_slice())
        .then(|| yaml::parse(&original))
        .transpose()?;
    for (key, service) in &mut data.services {
        if let Some(route) = &mut service.routing {
            // User-declared overrides are workload data, never evidence of
            // the project name selected by the frontend.
            let generated = original_doc
                .as_ref()
                .and_then(|doc| doc.get("services")?.get(key))
                .is_some_and(|original| {
                    !compose::routing::declares_dev_host(original.get("environment"))
                });
            if !generated
                || options.branch.is_some_and(|branch| {
                    !route
                        .project_host
                        .as_ref()
                        .is_some_and(|host| host.starts_with(&format!("{branch}.")))
                })
            {
                route.project_host = None;
            }
        }
    }
    if let Some(original_doc) = original_doc {
        data.original_compose_sha256 = Some(format!("{:x}", crate::Hex(Sha256::digest(&original))));
        data.original_environment_files = compose::original_environment_files(
            source,
            path.parent().expect("compose parent"),
            &original_doc,
        )?
        .difference(&environment_files)
        .cloned()
        .collect();
        environment_files.extend(data.original_environment_files.iter().cloned());
    }
    data.source_selection = source::inventory(source, &environment_files, &mut data.diagnostics)?;
    data.source_limit_bytes = source_budget::configured_limit(source)?;
    let needs_registry = data
        .services
        .values()
        .any(|service| service.active && service.dependency_cache.is_some());
    if needs_registry {
        data.registry = registry::read(source)?;
    }
    data.diagnostics.sort_by(|a, b| {
        (&a.severity, &a.code, &a.field, &a.message).cmp(&(
            &b.severity,
            &b.code,
            &b.field,
            &b.message,
        ))
    });
    data.enrollment_compatible = !data.diagnostics.iter().any(|d| d.severity == "error");
    // Re-read only the explicitly selected config; a changed plan is never silently enrolled.
    if source::read_compose(&path)? != original {
        return Err(problem(
            "compose_changed",
            "Compose input changed during planning.",
        ));
    }
    if needs_registry && registry::read(source)? != data.registry {
        return Err(problem(
            "registry_changed",
            "Project registry configuration changed during planning; values omitted.",
        ));
    }
    generated::validate_plan(&data)?;
    let plan_id = identity(&data)?;
    let existing = enrollment::read(candidate, source, &data.namespace)?;
    let enrollment_diff = match existing {
        None => EnrollmentDiff {
            state: "new".into(),
            prior_plan_id: None,
            added_services: data.services.keys().cloned().collect(),
            removed_services: vec![],
            compose_changed: false,
            source_selection_changed: false,
        },
        Some(previous) => EnrollmentDiff {
            state: if previous.plan_id == plan_id {
                "unchanged"
            } else {
                "different-plan-replacement-not-implemented"
            }
            .into(),
            prior_plan_id: Some(previous.plan_id),
            added_services: data
                .services
                .keys()
                .filter(|k| !previous.plan.services.contains_key(*k))
                .cloned()
                .collect(),
            removed_services: previous
                .plan
                .services
                .keys()
                .filter(|k| !data.services.contains_key(*k))
                .cloned()
                .collect(),
            compose_changed: data.compose_sha256 != previous.plan.compose_sha256,
            source_selection_changed: data.source_selection.metadata_sha256
                != previous.plan.source_selection.metadata_sha256,
        },
    };
    let start_readiness = crate::provider::graph::compose_start_readiness(&data);
    let start_refusals = crate::provider::graph::compose_start_refusals(
        &data,
        &start_readiness,
        &Default::default(),
    );
    Ok(PlanReport {
        plan_id,
        plan: data,
        enrollment_diff,
        start_refusals,
        start_readiness,
    })
}
