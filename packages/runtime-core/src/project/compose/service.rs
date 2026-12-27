use super::super::*;
use super::fields::*;
use super::ports::{port_number, ports};
use serde_json::{Map, Value};
use std::{collections::BTreeSet, fs, os::unix::fs::MetadataExt};

fn build(
    project: &Path,
    base: &Path,
    value: Option<&Value>,
    field: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Option<BuildPlan>, CandidateError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let (context, dockerfile, target, args) = match value {
        Value::String(s) => (s.as_str(), "Dockerfile", None, BTreeMap::new()),
        Value::Object(m) => {
            keys(
                m,
                &["context", "dockerfile", "target", "args"],
                field,
                diagnostics,
            );
            let target = optional_text(m.get("target"))?;
            if let Some(target) = &target {
                identifier(target)?;
            }
            (
                m.get("context").map(string).transpose()?.unwrap_or("."),
                m.get("dockerfile")
                    .map(string)
                    .transpose()?
                    .unwrap_or("Dockerfile"),
                target,
                redacted_map(m.get("args"), true)?,
            )
        }
        _ => {
            return Err(problem(
                "invalid_build",
                "Build must be a local context string or mapping.",
            ));
        }
    };
    let context = source::resolve(project, base, context, false)?;
    if !context.is_dir() {
        return Err(problem(
            "invalid_build",
            "Build context must be an existing project directory.",
        ));
    }
    let dockerfile = source::resolve(project, &context, dockerfile, false)?;
    if !dockerfile.is_file() {
        return Err(problem(
            "invalid_build",
            "Dockerfile must be an existing regular project file.",
        ));
    }
    Ok(Some(BuildPlan { context:relative(project,&context), dockerfile:relative(project,&dockerfile), target, arguments:args, context_policy:"filtered node-native source; Dockerfile is not executed or read; actual build qualification remains WU04/WU07".into() }))
}
/// Docker Desktop's host file-sharing consistency settings. They never change
/// what a container sees.
const HOST_CONSISTENCY_HINTS: [&str; 3] = ["consistent", "cached", "delegated"];

/// Parses the optional third field of a short mount (`source:target:MODE`).
///
/// `ro` and `rw` are the only modes that change the mount. The consistency
/// hints above and the SELinux relabel flags `z`/`Z` configure the Docker
/// host, not the container; the native guest shares source one way and has no
/// SELinux policy, so they are accepted and ignored. The second value reports
/// whether any such hint was present. Everything else (`nocopy`, propagation
/// modes, unknown or empty words, both `ro` and `rw`) still refuses: those
/// change behaviour this backend does not implement.
fn short_mount_mode(mode: Option<&str>) -> Result<(bool, bool), CandidateError> {
    let Some(mode) = mode else {
        return Ok((false, false));
    };
    let mut access = None;
    let mut hinted = false;
    for word in mode.split(',') {
        match word {
            "ro" | "rw" if access.is_none() => access = Some(word == "ro"),
            "z" | "Z" => hinted = true,
            word if HOST_CONSISTENCY_HINTS.contains(&word) => hinted = true,
            _ => {
                return Err(problem(
                    "unsupported_mount_option",
                    "Mount modes are ro or rw, optionally with the host-only hints cached, delegated, consistent, z or Z.",
                ));
            }
        }
    }
    Ok((access.unwrap_or(false), hinted))
}

fn host_hint_ignored(field: &str) -> Diagnostic {
    Diagnostic::warning(
        "mount_host_hint_ignored",
        field,
        "A host file-sharing hint on this mount (cached, delegated, consistent, z or Z) has no effect on the native backend and was ignored.",
    )
}

/// Volume names with this prefix belong to anonymous mounts and cannot be authored.
pub(crate) const ANONYMOUS_PREFIX: &str = "hack-anonymous-";

/// The owned volume that stores one service's anonymous mount. The name
/// depends only on the service and the reviewed target, so every review of an
/// unchanged file finds the same storage, and two services never share one.
fn anonymous_volume(service: &str, target: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(service.as_bytes());
    hash.update([0]);
    hash.update(target.as_bytes());
    format!(
        "{ANONYMOUS_PREFIX}{:.16}",
        format!("{:x}", crate::Hex(hash.finalize()))
    )
}

/// Refusal for an authored volume name, mount source or cache-volume label
/// that carries the generated prefix.
pub(super) fn reserved_volume_name() -> CandidateError {
    problem(
        "reserved_volume_name",
        "Volume names that start with hack-anonymous- are reserved for anonymous volumes.",
    )
}

fn anonymous_volume_plan() -> VolumePlan {
    VolumePlan {
        driver: "local".into(),
        ownership:
            "new candidate namespace; generated for an anonymous mount; retained on ordinary stop"
                .into(),
        disposable_caches: Vec::new(),
    }
}

fn mounts(
    project: &Path,
    base: &Path,
    value: Option<&Value>,
    service: &str,
    declared: &mut BTreeMap<String, VolumePlan>,
    field: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Vec<MountPlan>, CandidateError> {
    let Some(value) = value else {
        return Ok(vec![]);
    };
    let values = value
        .as_array()
        .ok_or_else(|| problem("invalid_mount", "Volumes must be a list."))?;
    let mut result = Vec::new();
    let mut targets = BTreeSet::new();
    for value in values {
        let (kind, from, to, read_only, subpath) = match value {
            Value::String(s) => {
                let parts: Vec<_> = s.split(':').collect();
                // A lone absolute path names no source: an anonymous volume,
                // the only short form Compose reads that way.
                if parts.len() == 1 && parts[0].starts_with('/') {
                    ("volume", None, parts[0], false, None)
                } else {
                    if !(2..=3).contains(&parts.len()) {
                        return Err(problem(
                            "invalid_mount",
                            "Use source:target[:ro|rw] or one absolute path for an anonymous volume; colon-bearing paths are outside this subset.",
                        ));
                    }
                    let (readonly, hinted) = short_mount_mode(parts.get(2).copied())?;
                    if hinted {
                        diagnostics.push(host_hint_ignored(field));
                    }
                    (
                        if parts[0].starts_with('.') || parts[0].starts_with('/') {
                            "bind"
                        } else {
                            "volume"
                        },
                        Some(parts[0]),
                        parts[1],
                        readonly,
                        None,
                    )
                }
            }
            Value::Object(m) => {
                let subpath = if let Some(options) = m.get("volume") {
                    let options = options.as_object().ok_or_else(|| {
                        problem("invalid_mount", "Volume options must be an object.")
                    })?;
                    keys(options, &["subpath"], field, diagnostics);
                    let selected =
                        string(options.get("subpath").ok_or_else(|| {
                            problem("invalid_mount", "Volume subpath is required.")
                        })?)?;
                    if !super::super::valid_volume_subpath(selected)
                        || m.get("type")
                            .and_then(Value::as_str)
                            .is_some_and(|kind| kind != "volume")
                    {
                        return Err(problem(
                            "invalid_mount",
                            "Volume subpath must be a bounded canonical relative directory.",
                        ));
                    }
                    Some(selected.to_owned())
                } else {
                    None
                };
                keys(
                    m,
                    &[
                        "type",
                        "source",
                        "target",
                        "read_only",
                        "volume",
                        "consistency",
                    ],
                    field,
                    diagnostics,
                );
                if let Some(consistency) = m.get("consistency") {
                    if !HOST_CONSISTENCY_HINTS.contains(&string(consistency)?) {
                        return Err(problem(
                            "unsupported_mount_option",
                            "Mount consistency must be consistent, cached or delegated.",
                        ));
                    }
                    diagnostics.push(host_hint_ignored(field));
                }
                let kind = m.get("type").map(string).transpose()?.unwrap_or("volume");
                let source = match m.get("source") {
                    Some(source) => Some(string(source)?),
                    // A whole volume without a source is an anonymous volume. A
                    // bind has nothing to share, and a subpath has nothing to select.
                    None if kind == "volume" && subpath.is_none() => None,
                    None => return Err(problem("invalid_mount", "Mount source is required.")),
                };
                (
                    kind,
                    source,
                    string(
                        m.get("target")
                            .ok_or_else(|| problem("invalid_mount", "Mount target is required."))?,
                    )?,
                    boolean(m.get("read_only"), false)?,
                    subpath,
                )
            }
            _ => return Err(problem("invalid_mount", "Invalid mount form.")),
        };
        let target = safe_absolute(to)?;
        if target == "/"
            || ["/proc", "/sys", "/dev", "/run", "/var/run"]
                .iter()
                .any(|p| target == *p || target.starts_with(&format!("{p}/")))
        {
            diagnostics.push(Diagnostic::error(
                "reserved_mount_target",
                field,
                "Root, kernel and runtime socket directories cannot be replaced by project mounts.",
            ));
        }
        if !targets.insert(target.clone()) {
            return Err(problem(
                "duplicate_mount_target",
                "Mount targets must be unique per service.",
            ));
        }
        if from.is_some_and(|from| from.contains('$') || from.starts_with('~')) {
            diagnostics.push(Diagnostic::error("unresolved_mount_source",field,"Interpolated or home-relative mount sources are not resolved from ambient environment. Credential directories require scoped credential delivery; declare ordinary source paths relative to the project."));
            result.push(MountPlan {
                subpath,
                kind: "unresolved".into(),
                source: "[unresolved]".into(),
                target,
                read_only,
                source_policy: "refused; no host environment lookup or credential-directory mount"
                    .into(),
            });
            continue;
        }
        let (source, policy) = match (kind, from) {
            ("bind", Some(from)) => (
                relative(project, &source::resolve(project, base, from, false)?),
                "filtered node-native source; never a direct host mount",
            ),
            // No authored volume, mount source or cache label can carry the
            // prefix, and targets are unique per service, so only a hash
            // collision can find the name taken.
            ("volume", None) => {
                let name = anonymous_volume(service, &target);
                if declared
                    .insert(name.clone(), anonymous_volume_plan())
                    .is_some()
                {
                    return Err(problem(
                        "invalid_mount",
                        "Two anonymous volumes resolve to the same owned volume.",
                    ));
                }
                diagnostics.push(Diagnostic::warning(
                    "anonymous_volume_named",
                    field,
                    "An anonymous volume on this service is stored as a named volume this project owns. Unlike Compose, it is kept across hack down and is not filled again from a rebuilt image.",
                ));
                (
                    name,
                    "candidate-owned volume generated for an anonymous mount",
                )
            }
            ("volume", Some(from)) => {
                identifier(from)?;
                if from.starts_with(ANONYMOUS_PREFIX) {
                    return Err(reserved_volume_name());
                }
                if !declared.contains_key(from) {
                    diagnostics.push(Diagnostic::error(
                        "undeclared_volume",
                        field,
                        "Named volumes must be declared and owned by this candidate.",
                    ));
                }
                (
                    from.into(),
                    "candidate-owned volume; no existing v4/global volume adoption",
                )
            }
            _ => {
                diagnostics.push(Diagnostic::error(
                    "unsupported_mount_type",
                    field,
                    "Only project-local bind source and owned named volumes are modeled.",
                ));
                ("[unsupported]".into(), "unsupported")
            }
        };
        result.push(MountPlan {
            subpath,
            kind: if ["bind", "volume"].contains(&kind) {
                kind.into()
            } else {
                "[unsupported]".into()
            },
            source,
            target,
            read_only,
            source_policy: policy.into(),
        });
    }
    Ok(result)
}
fn dependencies(
    value: Option<&Value>,
    field: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<BTreeMap<String, DependencyPlan>, CandidateError> {
    let mut result = BTreeMap::new();
    match value {
        None => {}
        Some(Value::Array(values)) => {
            for value in values {
                let name = string(value)?;
                identifier(name)?;
                if result
                    .insert(
                        name.into(),
                        DependencyPlan {
                            condition: "service_started".into(),
                            required: true,
                        },
                    )
                    .is_some()
                {
                    return Err(problem(
                        "duplicate_dependency",
                        "Dependency declared more than once.",
                    ));
                }
            }
        }
        Some(Value::Object(values)) => {
            for (name, value) in values {
                identifier(name)?;
                let m = object(value)?;
                keys(m, &["condition", "required", "restart"], field, diagnostics);
                let required = boolean(m.get("required"), true)?;
                if boolean(m.get("restart"), false)? {
                    diagnostics.push(Diagnostic::error(
                        "unsupported_dependency_option",
                        field,
                        "Restart-propagating dependencies are not supported by this subset.",
                    ));
                }
                let condition = m
                    .get("condition")
                    .map(string)
                    .transpose()?
                    .unwrap_or("service_started");
                if ![
                    "service_started",
                    "service_healthy",
                    "service_completed_successfully",
                ]
                .contains(&condition)
                {
                    return Err(problem(
                        "invalid_dependency_condition",
                        "Unsupported dependency condition.",
                    ));
                }
                result.insert(
                    name.clone(),
                    DependencyPlan {
                        condition: condition.into(),
                        required,
                    },
                );
            }
        }
        _ => {
            return Err(problem(
                "invalid_dependency",
                "depends_on must be a list or mapping.",
            ));
        }
    }
    Ok(result)
}
fn health(
    value: Option<&Value>,
    field: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Option<HealthPlan>, CandidateError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let m = object(value)?;
    keys(
        m,
        &[
            "test",
            "disable",
            "interval",
            "timeout",
            "start_period",
            "start_interval",
            "retries",
            "x-hack-http",
        ],
        field,
        diagnostics,
    );
    let native_http = m
        .get("x-hack-http")
        .map(|value| {
            let probe: crate::provider::http_probe::HttpProbe =
                serde_json::from_value(value.clone()).map_err(|_| {
                    problem("invalid_healthcheck", "Invalid native HTTP declaration.")
                })?;
            probe.validate()?;
            if probe.policy.is_some() {
                return Err(problem(
                    "invalid_healthcheck",
                    "Native HTTP policy is generated from routing, not authored in a healthcheck.",
                ));
            }
            if m.keys().any(|key| key != "x-hack-http") {
                return Err(problem(
                    "invalid_healthcheck",
                    "Native HTTP cannot be combined with command health settings.",
                ));
            }
            Ok(probe)
        })
        .transpose()?;
    let mut disabled = boolean(m.get("disable"), false)?;
    let test = match m.get("test") {
        Some(Value::String(text)) => Some(CommandPlan {
            form: "CMD-SHELL".into(),
            arguments: vec![redacted(text)?],
            review_field: format!("{field}.test"),
        }),
        Some(Value::Array(values)) => {
            let kind = values.first().map(string).transpose()?.unwrap_or("");
            if !["CMD", "CMD-SHELL", "NONE"].contains(&kind) {
                return Err(problem(
                    "invalid_healthcheck",
                    "Health test must begin with CMD, CMD-SHELL or NONE.",
                ));
            }
            if (kind == "NONE" && values.len() != 1)
                || (kind == "CMD-SHELL" && values.len() != 2)
                || (kind == "CMD" && values.len() < 2)
            {
                return Err(problem(
                    "invalid_healthcheck",
                    "Invalid health test argument count.",
                ));
            }
            disabled |= kind == "NONE";
            Some(CommandPlan {
                form: kind.into(),
                arguments: values[1..]
                    .iter()
                    .map(|v| redacted(string(v)?))
                    .collect::<Result<_, _>>()?,
                review_field: format!("{field}.test"),
            })
        }
        None => None,
        _ => return Err(problem("invalid_healthcheck", "Invalid health test form.")),
    };
    Ok(Some(HealthPlan {
        native_http,
        disabled,
        test,
        interval_nanos: duration(m.get("interval"))?,
        timeout_nanos: duration(m.get("timeout"))?,
        start_period_nanos: duration(m.get("start_period"))?,
        start_interval_nanos: duration(m.get("start_interval"))?,
        retries: m.get("retries").map(positive_u32).transpose()?,
    }))
}

pub(super) fn environment_files(
    project: &Path,
    base: &Path,
    value: Option<&Value>,
    field: &str,
    diagnostics: &mut Vec<Diagnostic>,
    ownership_only: bool,
) -> Result<Vec<String>, CandidateError> {
    let values: Vec<&Value> = match value {
        None => vec![],
        Some(Value::Array(v)) => v.iter().collect(),
        Some(v) => vec![v],
    };
    let mut result = Vec::new();
    for value in values {
        let required = !ownership_only
            && match value {
                Value::Object(m) => boolean(m.get("required"), true)?,
                _ => true,
            };
        let path = if let Value::Object(m) = value {
            keys(m, &["path", "required", "format"], field, diagnostics);
            if m.get("format")
                .is_some_and(|v| !matches!(v.as_str(), Some("" | "raw")))
            {
                diagnostics.push(Diagnostic::error("unsupported_env_file_mode",field,"Only default and raw env_file formats are modeled. Their contents are never read during planning."));
            }
            string(
                m.get("path")
                    .ok_or_else(|| problem("invalid_env_file", "env_file.path is required."))?,
            )?
        } else {
            string(value)?
        };
        let resolved = if required {
            source::resolve(project, base, path, true)?
        } else {
            source::resolve_optional_env_file(project, base, path)?
        };
        if resolved
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                matches!(source::folded_name(name).as_str(), ".gitignore" | ".ignore")
            })
        {
            return Err(problem(
                "conflicting_environment_owner",
                "An environment input cannot also own source ignore rules.",
            ));
        }
        match fs::symlink_metadata(&resolved) {
            Ok(metadata) if metadata.is_file() && metadata.nlink() == 1 => {}
            Err(error) if !required && error.kind() == std::io::ErrorKind::NotFound => {}
            _ => {
                return Err(problem(
                    "invalid_env_file",
                    "env_file must refer to a regular file; its contents are not loaded.",
                ));
            }
        }
        let relative = relative(project, &resolved);
        // This is an ownership inventory, not a parser execution order. Repeated
        // Compose inputs are read in order by the private normalizer, while one
        // exclusion per path protects snapshot and future live-share contents.
        if !result.contains(&relative) {
            result.push(relative);
        }
    }
    Ok(result)
}
/// Normalize one Compose network alias as an exact DNS name. Compose accepts
/// underscores in names, so labels may contain them; case is folded because
/// DNS lookups are case-insensitive. Interpolated aliases are not reviewable.
pub(super) fn network_alias(value: &str) -> Option<String> {
    let name = value.to_ascii_lowercase();
    let valid = !name.is_empty()
        && name.len() <= 253
        && name.is_ascii()
        && name.parse::<std::net::IpAddr>().is_err()
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with(['-', '_'])
                && !label.ends_with(['-', '_'])
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        });
    valid.then_some(name)
}

/// Declared attachments in order, plus normalized extra aliases per network.
pub(super) type ServiceNetworks = (Vec<String>, BTreeMap<String, Vec<String>>);

fn attachment_aliases(
    service: &str,
    value: &Value,
    field: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Vec<String>, CandidateError> {
    if value.is_null() {
        return Ok(vec![]);
    }
    let attachment = object(value)?;
    keys(attachment, &["aliases"], field, diagnostics);
    let Some(declared) = attachment.get("aliases") else {
        return Ok(vec![]);
    };
    let invalid = |diagnostics: &mut Vec<Diagnostic>, message: &str| {
        diagnostics.push(Diagnostic::error(
            "invalid_network_alias",
            &format!("{field}.aliases"),
            message,
        ));
    };
    let Value::Array(entries) = declared else {
        invalid(
            diagnostics,
            "Network aliases must be a list of literal DNS names.",
        );
        return Ok(vec![]);
    };
    if entries.len() > MAX_NETWORK_ALIASES {
        invalid(
            diagnostics,
            "At most 8 network aliases are accepted per service attachment.",
        );
        return Ok(vec![]);
    }
    let own = service.to_ascii_lowercase();
    let mut result = BTreeSet::new();
    for entry in entries {
        let Some(text) = entry.as_str() else {
            invalid(
                diagnostics,
                "Network aliases must be a list of literal DNS names.",
            );
            continue;
        };
        if text.contains('$') {
            invalid(
                diagnostics,
                "Interpolated network aliases are not reviewable; declare a literal DNS name.",
            );
            continue;
        }
        let Some(alias) = network_alias(text) else {
            invalid(
                diagnostics,
                "A network alias must be an exact DNS name; values omitted.",
            );
            continue;
        };
        // The service name is always an alias; repeating it is a no-op.
        if alias != own && !result.insert(alias) {
            invalid(
                diagnostics,
                "Network aliases must be unique per attachment.",
            );
        }
    }
    Ok(result.into_iter().collect())
}

fn service_networks(
    service: &str,
    value: Option<&Value>,
    diagnostics: &mut Vec<Diagnostic>,
    field: &str,
) -> Result<ServiceNetworks, CandidateError> {
    let mut aliases = BTreeMap::new();
    let result = match value {
        None => vec!["default".into()],
        Some(Value::Array(_)) => strings(value)?,
        Some(Value::Object(m)) => {
            for (network, value) in m {
                identifier(network)?;
                // Diagnostics keep the attachment-independent field path:
                // network names are project details and stay out of reports.
                let declared = attachment_aliases(service, value, field, diagnostics)?;
                if !declared.is_empty() {
                    aliases.insert(network.clone(), declared);
                }
            }
            m.keys().cloned().collect()
        }
        _ => {
            return Err(problem(
                "invalid_network",
                "Service networks must be a list or mapping.",
            ));
        }
    };
    for name in &result {
        identifier(name)?;
    }
    if result
        .iter()
        .collect::<std::collections::BTreeSet<_>>()
        .len()
        != result.len()
    {
        return Err(problem(
            "invalid_network",
            "Service network declarations must be unique.",
        ));
    }
    Ok((result, aliases))
}
fn limits(
    m: &Map<String, Value>,
    field: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<LimitsPlan, CandidateError> {
    let mut cpus = m.get("cpus").map(number).transpose()?;
    let mut memory = m.get("mem_limit").map(bytes).transpose()?;
    let mut pids = m.get("pids_limit").map(positive_u32).transpose()?;
    if let Some(deploy) = m.get("deploy") {
        let deploy = object(deploy)?;
        keys(
            deploy,
            &["resources"],
            &format!("{field}.deploy"),
            diagnostics,
        );
        if let Some(resources) = deploy.get("resources") {
            let resources = object(resources)?;
            keys(
                resources,
                &["limits"],
                &format!("{field}.deploy.resources"),
                diagnostics,
            );
            if let Some(value) = resources.get("limits") {
                let value = object(value)?;
                keys(
                    value,
                    &["cpus", "memory", "pids"],
                    &format!("{field}.deploy.resources.limits"),
                    diagnostics,
                );
                let dc = value.get("cpus").map(number).transpose()?;
                let dm = value.get("memory").map(bytes).transpose()?;
                let dp = value.get("pids").map(positive_u32).transpose()?;
                if cpus.zip(dc).is_some_and(|(a, b)| a != b)
                    || memory.zip(dm).is_some_and(|(a, b)| a != b)
                    || pids.zip(dp).is_some_and(|(a, b)| a != b)
                {
                    diagnostics.push(Diagnostic::error(
                        "conflicting_limits",
                        field,
                        "Service and deploy resource limits disagree.",
                    ));
                }
                cpus = cpus.or(dc);
                memory = memory.or(dm);
                pids = pids.or(dp);
            }
        }
    }
    if cpus.is_some_and(|v| v > 1024.0) {
        return Err(problem(
            "invalid_limit",
            "CPU limit exceeds the planner's bounded range.",
        ));
    }
    Ok(LimitsPlan {
        cpus,
        memory_bytes: memory,
        pids,
        shared_memory_bytes: m.get("shm_size").map(bytes).transpose()?,
    })
}
pub(super) fn compile(
    project: &Path,
    base: &Path,
    values: &Map<String, Value>,
    profiles: &[String],
    volumes: &mut BTreeMap<String, VolumePlan>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<BTreeMap<String, ServicePlan>, CandidateError> {
    if values.is_empty() || values.len() > super::super::MAX_COMPOSE_SERVICES {
        return Err(problem(
            "service_budget",
            "Compose requires 1 to 64 services in WU03.",
        ));
    }
    let mut result = BTreeMap::new();
    let mut first_error = None;
    let mut findings = Vec::new();
    for (name, value) in values {
        let one = Map::from_iter([(name.clone(), value.clone())]);
        match compile_services(project, base, &one, profiles, volumes, diagnostics) {
            Ok(services) => result.extend(services),
            Err(mut error) if error.code == "invalid_dependency_cache" => {
                if let Some(details) = &mut error.refusals {
                    findings.extend(
                        std::mem::take(&mut details.configuration_refusals)
                            .into_iter()
                            .map(|item| item.with_service(name)),
                    );
                }
                if first_error.is_none() {
                    first_error = Some(error.with_service(name));
                }
            }
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    match first_error {
        Some(error) if error.code == "invalid_dependency_cache" => {
            Err(error.with_configuration_refusals(findings))
        }
        Some(error) => Err(error),
        None => Ok(result),
    }
}

fn compile_services(
    project: &Path,
    base: &Path,
    values: &Map<String, Value>,
    profiles: &[String],
    volumes: &mut BTreeMap<String, VolumePlan>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<BTreeMap<String, ServicePlan>, CandidateError> {
    let mut result = BTreeMap::new();
    for (name, value) in values {
        identifier(name)?;
        let field = format!("services.{name}");
        let m = object(value)?;
        let environment_unsets = super::environment_unsets(m)?.into_iter().collect();
        keys(
            m,
            &[
                "image",
                "build",
                "command",
                "entrypoint",
                "profiles",
                "volumes",
                "depends_on",
                "environment",
                "x-hack-unset-environment",
                "extra_hosts",
                "env_file",
                "healthcheck",
                "ports",
                "expose",
                "networks",
                "network_mode",
                "cpus",
                "mem_limit",
                "pids_limit",
                "shm_size",
                "deploy",
                "read_only",
                "init",
                "restart",
                "working_dir",
                "user",
                "platform",
                "x-hack-amd64-emulation",
                "labels",
                "logging",
                "stop_grace_period",
                "stop_signal",
                "privileged",
                "stdin_open",
                "tty",
                "cap_add",
                "cap_drop",
            ],
            &field,
            diagnostics,
        );
        if boolean(m.get("privileged"), false)? {
            diagnostics.push(Diagnostic::error(
                "privileged_service",
                &field,
                "Privileged containers cannot be enrolled.",
            ));
        }
        let capabilities = super::super::capabilities::review(
            m.get("cap_add"),
            m.get("cap_drop"),
            &field,
            diagnostics,
        )?;
        let image = image(m.get("image"), diagnostics, &format!("{field}.image"))?;
        let build = build(
            project,
            base,
            m.get("build"),
            &format!("{field}.build"),
            diagnostics,
        )?;
        if image.is_none() && build.is_none() {
            diagnostics.push(Diagnostic::error(
                "missing_service_source",
                &field,
                "A service needs a literal image or local build context.",
            ));
        }
        let mut declared_profiles = strings(m.get("profiles"))?;
        for profile in &declared_profiles {
            identifier(profile)?;
        }
        declared_profiles.sort();
        declared_profiles.dedup();
        let active =
            declared_profiles.is_empty() || declared_profiles.iter().any(|p| profiles.contains(p));
        let network_mode = m
            .get("network_mode")
            .map(string)
            .transpose()?
            .unwrap_or("project-networks");
        if !["project-networks", "none"].contains(&network_mode) {
            diagnostics.push(Diagnostic::error(
                "unsupported_network_mode",
                &field,
                "Host, service and container network namespace sharing are not supported.",
            ));
        }
        if m.contains_key("networks") && m.contains_key("network_mode") {
            diagnostics.push(Diagnostic::error(
                "conflicting_network_owners",
                &field,
                "networks and network_mode cannot both own the service network.",
            ));
        }
        let (networks, network_aliases) = if network_mode == "none" {
            (vec![], BTreeMap::new())
        } else {
            service_networks(
                name,
                m.get("networks"),
                diagnostics,
                &format!("{field}.networks"),
            )?
        };
        let restart = m
            .get("restart")
            .map(string)
            .transpose()?
            .unwrap_or("no")
            .to_owned();
        if !["no", "always", "unless-stopped", "on-failure"].contains(&restart.as_str())
            && !restart
                .strip_prefix("on-failure:")
                .is_some_and(|n| n.parse::<u32>().is_ok_and(|n| n > 0))
        {
            return Err(problem("invalid_restart", "Unsupported restart policy."));
        }
        let labels = redacted_map(m.get("labels"), false)?;
        let parsed_routing = super::routing::declaration(m.get("labels"));
        let routing_invalid = parsed_routing.is_err();
        let (routing, inert_route_labels) = match parsed_routing.ok().flatten() {
            Some(super::routing::Declaration::Route(mut route)) => {
                route.project_host = super::routing::project_host(&route, m.get("environment"));
                (Some(route), false)
            }
            Some(super::routing::Declaration::Inert) => (None, true),
            None => (None, false),
        };
        if inert_route_labels {
            diagnostics.push(Diagnostic::warning(
                "inert_route_declaration",
                &format!("{field}.labels"),
                "Route hostnames without caddy.reverse_proxy carry no traffic; no route, hostname claim or relay is created, as with the Compose router.",
            ));
        }
        if routing.is_some() {
            diagnostics.push(Diagnostic::warning(
                "route_binding_required",
                &format!("{field}.labels"),
                "Local HTTPS intent requires a healthy owned service endpoint and an exclusive hostname publication; label declarations alone do not install routes or permit graph execution.",
            ));
        }
        let dependency_cache = super::dependency_cache::parse(m.get("labels"))?;
        if let Some(cache) = &dependency_cache {
            if !volumes.contains_key(&cache.volume) {
                return Err(problem(
                    "invalid_dependency_cache",
                    "Dependency cache volume must be declared; values omitted.",
                ).with_configuration_refusals(vec![crate::error::ConfigurationRefusal::new("labels.hack.dependencies.cache-volume", "The dependency-cache volume is not declared.", "Declare the named volume at top level and mount it in the initializer service.")]));
            }
            // A shared dependency cache outlives and is consumed beyond one graph.
            if !volumes[&cache.volume].disposable_caches.is_empty() {
                return Err(problem(
                    "invalid_disposable_cache",
                    "A shared dependency cache volume cannot declare disposable cache directories.",
                ));
            }
            diagnostics.push(Diagnostic::warning("dependency_cache_binding_required", &format!("{field}.labels"), "Dependency cache execution requires a verified source revision, pinned installer image and shared cache binding; declaration alone is not a completed install."));
        }
        // Hack's own one-shot marker is a completion role, not ownership: only
        // its exact key is exempt below, and only its literal `true` value is a
        // declaration. Other `hack.*` keys keep the ownership refusal.
        let one_shot = match super::one_shot::parse(m.get("labels")) {
            super::one_shot::Declaration::Absent => false,
            super::one_shot::Declaration::OneShot => true,
            super::one_shot::Declaration::Invalid => {
                diagnostics.push(Diagnostic::error(
                    "invalid_one_shot_label",
                    &format!("{field}.labels"),
                    "The one-shot label accepts only the literal string value true; values omitted.",
                ));
                false
            }
        };
        if one_shot && ["always", "unless-stopped"].contains(&restart.as_str()) {
            diagnostics.push(Diagnostic::error(
                "nonterminating_one_shot",
                &format!("{field}.restart"),
                "A one-shot service cannot use an unconditional restart policy.",
            ));
        }
        if one_shot && routing.is_some() {
            diagnostics.push(Diagnostic::error(
                "one_shot_route_conflict",
                &format!("{field}.labels"),
                "A one-shot service finishes, so it cannot also declare local HTTPS routing.",
            ));
        }
        if routing_invalid
            || labels.keys().any(|key| {
                // Authored ownership metadata is inert; only fresh generated
                // Engine labels can prove ownership.
                !(dependency_cache.is_some() && super::dependency_cache::recognized(key))
                    && !(routing.is_some() && super::routing::recognized(key))
                    && !super::one_shot::recognized(key)
                    && !(inert_route_labels && super::routing::recognized_inert(key))
                    && !super::inert_metadata_label(key)
            })
        {
            diagnostics.push(Diagnostic::error(
                "external_route_or_owner_label",
                &format!("{field}.labels"),
                "Existing router and runtime ownership labels are not adopted by the candidate.",
            ));
        }
        if labels.keys().any(|key| super::inert_metadata_label(key)) {
            diagnostics.push(Diagnostic::warning(
                "labels_not_applied",
                &format!("{field}.labels"),
                "Metadata labels on this service are not applied to native containers; nothing inside the native runtime reads them.",
            ));
        }
        let logging = if let Some(value) = m.get("logging") {
            let map = object(value)?;
            keys(
                map,
                &["driver", "options"],
                &format!("{field}.logging"),
                diagnostics,
            );
            let driver = map
                .get("driver")
                .map(string)
                .transpose()?
                .unwrap_or("json-file");
            if !["json-file", "local", "none"].contains(&driver) {
                diagnostics.push(Diagnostic::error("external_logging_driver",&format!("{field}.logging"),"Only local, json-file and none logging drivers are modeled; external sinks are not adopted."));
            }
            if let Some(options) = map.get("options") {
                object(options)?;
            }
            if ["json-file", "local", "none"].contains(&driver) {
                diagnostics.push(Diagnostic::warning(
                    "logging_not_applied",
                    &format!("{field}.logging"),
                    "This logging configuration is not applied; native keeps its own bounded container logs, read with hack logs.",
                ));
            }
            Some(LoggingPlan {
                driver: if ["json-file", "local", "none"].contains(&driver) {
                    driver.into()
                } else {
                    "[unsupported]".into()
                },
                options: redacted_map(map.get("options"), false)?,
            })
        } else {
            None
        };
        let platform = optional_text(m.get("platform"))?;
        if platform
            .as_deref()
            .is_some_and(|v| !["linux/arm64", "linux/arm64/v8", "linux/amd64"].contains(&v))
        {
            return Err(problem(
                "unsupported_platform",
                "Only Linux arm64/amd64 image platform declarations are modeled.",
            ));
        }
        let amd64_emulation = match m.get("x-hack-amd64-emulation") {
            None => None,
            Some(value) => Some(match value.as_str() {
                Some("prefer-native") => Amd64Emulation::PreferNative,
                Some("amd64") => Amd64Emulation::Amd64,
                _ => {
                    return Err(problem(
                        "invalid_compose_field",
                        "x-hack-amd64-emulation must be prefer-native or amd64.",
                    ));
                }
            }),
        };
        if amd64_emulation.is_some()
            && platform
                .as_deref()
                .is_some_and(|v| ["linux/arm64", "linux/arm64/v8"].contains(&v))
        {
            return Err(problem(
                "unsupported_platform",
                "x-hack-amd64-emulation cannot apply to a service that declares a Linux arm64 platform.",
            ));
        }
        let stdin_open = boolean(m.get("stdin_open"), false)?;
        let tty = boolean(m.get("tty"), false)?;
        if tty {
            diagnostics.push(Diagnostic::warning(
                "terminal_not_allocated",
                &format!("{field}.tty"),
                "Native services run without a pseudo-terminal; stdout and stderr stay separate and no host input is attached.",
            ));
        }
        let interactive = (stdin_open || tty).then_some(InteractivePlan { stdin_open, tty });
        // Invalid entries are reported by pointer and omitted from the plan so
        // authored text (including interpolation defaults) is never echoed.
        let mut exposed_ports = Vec::new();
        for (index, value) in strings(m.get("expose"))?.into_iter().enumerate() {
            let (port, protocol) = value.split_once('/').unwrap_or((&value, "tcp"));
            let message = match port_number(port) {
                Err(error) => Some(error.message),
                Ok(_) if !["tcp", "udp"].contains(&protocol) => {
                    Some("Invalid exposed port protocol.".into())
                }
                Ok(_) => None,
            };
            match message {
                Some(message) => diagnostics.push(Diagnostic::error(
                    "invalid_port",
                    &format!("{field}.expose[{index}]"),
                    &message,
                )),
                None => exposed_ports.push(value),
            }
        }
        let stop_signal = optional_text(m.get("stop_signal"))?;
        if stop_signal.as_deref().is_some_and(|v| {
            ![
                "SIGTERM", "SIGINT", "SIGQUIT", "SIGKILL", "SIGUSR1", "SIGUSR2", "TERM", "INT",
                "QUIT", "KILL", "USR1", "USR2",
            ]
            .contains(&v)
        }) {
            return Err(problem("invalid_stop_signal", "Unsupported stop signal."));
        }
        let host_entries = extra_host_entries(m.get("extra_hosts"))?;
        // A container's /etc/hosts entry would shadow its own network alias:
        // one owner per name, so the two declarations cannot share a name.
        if host_entries.iter().any(|(hostname, _)| {
            network_alias(hostname).is_some_and(|hostname| {
                network_aliases
                    .values()
                    .any(|aliases| aliases.contains(&hostname))
            })
        }) {
            diagnostics.push(Diagnostic::error(
                "network_alias_collision",
                &format!("{field}.networks"),
                "A network alias cannot also be one of the service's extra_hosts names; values omitted.",
            ));
        }
        let extra_hosts = host_entries
            .into_iter()
            .map(|(hostname, target)| {
                Ok(ExtraHostPlan {
                    hostname: redacted(&hostname)?,
                    target: redacted(&target)?,
                })
            })
            .collect::<Result<Vec<_>, CandidateError>>()?;
        if !extra_hosts.is_empty() {
            diagnostics.push(Diagnostic::warning(
                "explicit_dependency_binding_required", &format!("{field}.extra_hosts"),
                "Each declared alias requires a reviewed authenticated dependency binding before execution; ambient host-gateway routing is not enabled.",
            ));
        }
        let declared_mounts = mounts(
            project,
            base,
            m.get("volumes"),
            name,
            volumes,
            &format!("{field}.volumes"),
            diagnostics,
        )?;
        if dependency_cache.as_ref().is_some_and(|cache| {
            !declared_mounts
                .iter()
                .any(|mount| mount.kind == "volume" && mount.source == cache.volume)
        }) {
            return Err(problem(
                "invalid_dependency_cache",
                "Dependency cache volume must be mounted by its declaring service; values omitted.",
            ).with_configuration_refusals(vec![crate::error::ConfigurationRefusal::new("volumes", "The dependency-cache volume is not mounted by its initializer.", "Mount the declared cache volume in the service that declares hack.dependencies.cache-volume.")]));
        }
        let mut healthcheck = health(
            m.get("healthcheck"),
            &format!("{field}.healthcheck"),
            diagnostics,
        )?;
        // A routed service's command healthcheck cannot establish route
        // readiness, and an engine check is never run beside a native probe.
        // Use the inferred route probe in its place and say so (HACK-2324).
        if let (Some(route), Some(health)) = (&routing, &healthcheck)
            && !health.disabled
            && health.native_http.is_none()
            && health.test.is_some()
        {
            healthcheck = Some(HealthPlan {
                native_http: Some(crate::provider::http_probe::HttpProbe::inferred_route(
                    route.port,
                )),
                disabled: false,
                test: None,
                interval_nanos: None,
                timeout_nanos: None,
                start_period_nanos: None,
                start_interval_nanos: None,
                retries: None,
            });
            diagnostics.push(Diagnostic::warning(
                "route_command_healthcheck_replaced", &format!("{field}.healthcheck"),
                "The command healthcheck is not run on native: route readiness is an HTTP probe. Native sends GET / to the route port; a complete HTTP 200-499 response counts as ready, 5xx and timeouts do not. To probe a real health path, replace the healthcheck with healthcheck.x-hack-http, for example {port: <route port>, path: /health, interval_ms: 30000, timeout_ms: 1000, retries: 3, start_period_ms: 240000}. Those six fields are required. Until its first success the probe tries every 250 ms (start_interval_ms, optional, at most interval_ms); interval_ms applies after that.",
            ));
        }
        if !m.contains_key("healthcheck") {
            if let Some(route) = &routing {
                healthcheck = Some(HealthPlan {
                    native_http: Some(crate::provider::http_probe::HttpProbe::inferred_route(
                        route.port,
                    )),
                    disabled: false,
                    test: None,
                    interval_nanos: None,
                    timeout_nanos: None,
                    start_period_nanos: None,
                    start_interval_nanos: None,
                    retries: None,
                });
                diagnostics.push(Diagnostic::warning(
                    "inferred_route_probe", &format!("{field}.healthcheck"),
                    "Native infers a route-port probe requiring TCP and complete HTTP 200-499 response headers. HTTP 5xx, EOF, timeouts and non-HTTP responses are not ready. No explicit healthcheck was changed.",
                ));
            }
        }
        result.insert(name.clone(),ServicePlan {
            image,build,
            command:command(m.get("command"),&format!("{field}.command"))?,
            entrypoint:command(m.get("entrypoint"),&format!("{field}.entrypoint"))?,
            profiles:declared_profiles,active,
            dependencies:dependencies(m.get("depends_on"),&format!("{field}.depends_on"),diagnostics)?,
            mounts:declared_mounts,
            environment:redacted_map(m.get("environment"),true)?,environment_unsets,extra_hosts,
            environment_files:environment_files(project,base,m.get("env_file"),&format!("{field}.env_file"),diagnostics,false)?,
            environment_precedence:"Compose environment keys override explicitly listed env_file inputs; bare keys and references remain unresolved; no ambient/.env values are loaded".into(),
            healthcheck,
            ports:ports(m.get("ports"),&format!("{field}.ports"),diagnostics)?,exposed_ports,networks,network_aliases,network_mode:if ["project-networks", "none"].contains(&network_mode) {network_mode.into()} else {"[unsupported]".into()},
            limits:limits(m,&field,diagnostics)?,read_only:boolean(m.get("read_only"),false)?,init:boolean(m.get("init"),false)?,restart,
            working_dir:m.get("working_dir").map(|v| safe_absolute(string(v)?)).transpose()?,
            user:m.get("user").map(|v| match v {Value::String(s)=>redacted(s),Value::Number(n)=>redacted(&n.to_string()),_=>Err(problem("invalid_user","User must be a string or numeric identifier."))}).transpose()?,
            platform,amd64_emulation,labels,routing,dependency_cache,one_shot,inert_route_labels,interactive,logging,stop_grace_period_nanos:duration(m.get("stop_grace_period"))?,stop_signal,capabilities,
        });
    }
    Ok(result)
}
