//! Static admission for an image-only Compose file. Use the same plan,
//! normalized-file binding and start checks as the runtime executable. A
//! caller needing captured source, interpolation, adaptation, endpoints or
//! external providers still needs the full reviewer before it can say ready.
use super::{LIMIT, word};
use crate::{config, inputs, project::Project, settings};
use hack_runtime_core::{
    Candidate, Hex,
    project::{self, NormalizedComposeOptions, PlanOptions},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::Path, sync::atomic::AtomicUsize};

pub(crate) enum RuntimeFinding {
    Privileged {
        service: String,
        field: String,
    },
    PrivateRestart {
        service: String,
        field: String,
        policy: String,
    },
}

fn automatic(policy: &str) -> bool {
    matches!(policy, "always" | "unless-stopped" | "on-failure")
        || policy.strip_prefix("on-failure:").is_some_and(|n| {
            (1..=10).contains(&n.len())
                && !n.starts_with('0')
                && n.bytes().all(|b| b.is_ascii_digit())
        })
}

/// Host bindings also require a source review. Only review short-form
/// project volumes here. The planner validates targets and mount options.
fn project_volumes(doc: &Value) -> Option<()> {
    let declared = match doc.get("volumes") {
        None => None,
        Some(map) => {
            let volumes = map.as_object()?;
            for (name, definition) in volumes {
                if !word(name) || !(definition.is_null() || definition.as_object()?.is_empty()) {
                    return None;
                }
            }
            Some(volumes)
        }
    };
    for service in doc["services"].as_object()?.values() {
        if let Some(mounts) = service.get("volumes") {
            for mount in mounts.as_array()? {
                let (name, _) = mount.as_str()?.split_once(':')?;
                declared?.get(name)?;
            }
        }
    }
    Some(())
}

fn profiles(services: &Value, requested: Option<&str>) -> Option<Vec<String>> {
    let mut declared = BTreeSet::new();
    for service in services.as_object()?.values() {
        if service.as_object()?.keys().any(|name| {
            !matches!(
                name.as_str(),
                "image"
                    | "command"
                    | "entrypoint"
                    | "profiles"
                    | "privileged"
                    | "depends_on"
                    | "restart"
                    | "platform"
                    | "working_dir"
                    | "healthcheck"
                    | "user"
                    | "read_only"
                    | "init"
                    | "environment"
                    | "ports"
                    | "stop_grace_period"
                    | "volumes"
            )
        }) {
            return None;
        }
        if let Some(group) = service.get("profiles") {
            for item in group.as_array()? {
                declared.insert(item.as_str()?.to_owned());
            }
        }
    }
    let explicit = requested.filter(|s| s.split(',').any(|n| !settings::trim(n).is_empty()));
    let raw = match explicit {
        Some(s) => s.to_string(),
        None => settings::var("COMPOSE_PROFILES")?,
    };
    let mut selected = raw
        .split(',')
        .map(settings::trim)
        .filter(|s| !s.is_empty() && (explicit.is_some() || *s == "*" || declared.contains(*s)))
        .map(str::to_string)
        .collect::<Vec<_>>();
    if selected.iter().any(|s| s == "*") {
        selected = declared.into_iter().collect();
    }
    selected.sort();
    selected.dedup();
    settings::valid_profiles(&selected)?;
    Some(selected)
}

fn settings_and_primary(project: &Project) -> Option<(Value, Option<std::path::PathBuf>)> {
    if !inputs::absent(&project.dir.join("native")) || !inputs::absent(&project.dir.join(".env")) {
        return None;
    }
    let global = inputs::document(&project.dir.join("hack.config.json"))?;
    let cfg = match global {
        Some(raw) => serde_json::from_str::<Value>(&raw).ok()?,
        None => Value::Null,
    };
    let primary = config::compose_primary(project, &cfg, &AtomicUsize::new(0))?;
    for dir in std::iter::once(project.dir.clone()).chain(primary.iter().map(|p| p.join(".hack"))) {
        for item in std::fs::read_dir(dir).ok()? {
            let name = item.ok()?.file_name().to_str()?.to_ascii_lowercase();
            if name.starts_with("hack.secrets")
                || name.starts_with("hack.env")
                    && !(name.starts_with("hack.env.") && name.ends_with(".yaml"))
            {
                return None;
            }
        }
    }
    Some((cfg, primary))
}

#[derive(PartialEq)]
pub(crate) struct Input {
    pub file: std::path::PathBuf,
    pub doc: Value,
    pub profiles: Vec<String>,
    pub managed: Vec<String>,
    binding: [u8; 32],
}

impl Input {
    /// Use reviewed activity, not the presence of a service in the file.
    /// Private values cannot be replayed by the engine's restart policy.
    pub fn restart_notices(
        &self,
        findings: &mut Vec<RuntimeFinding>,
        active: impl Fn(&str) -> Option<bool>,
    ) -> Option<()> {
        let mut names = self.managed.iter().collect::<Vec<_>>();
        names.sort_by(|a, b| crate::output::locale_cmp(a, b));
        for name in names {
            if active(name)?
                && let Some(policy) = self.doc["services"][name]["restart"]
                    .as_str()
                    .filter(|s| automatic(s))
            {
                findings.push(RuntimeFinding::PrivateRestart {
                    service: name.clone(),
                    field: format!("services.{name}.restart"),
                    policy: policy.to_owned(),
                });
            }
        }
        Some(())
    }
}

pub(crate) fn input(project: &Project, expected: &str, requested: Option<&str>) -> Option<Input> {
    let (cfg, primary) = settings_and_primary(project)?;
    let file = project
        .dir
        .strip_prefix(&project.root)
        .ok()?
        .join("docker-compose.yml");
    let raw = settings::read_regular(&project.root.join(&file), LIMIT).ok()?;
    if raw.contains(&b'$') || format!("{:x}", Hex(Sha256::digest(&raw))) != expected {
        return None;
    }
    let mut doc: Value = serde_yaml_ng::from_slice(&raw).ok()?;
    // YAML escapes can introduce interpolation after the raw-byte check.
    let normalized = serde_json::to_vec(&doc).ok()?;
    if normalized.len() > LIMIT || normalized.contains(&b'$') {
        return None;
    }
    project_volumes(&doc)?;
    if doc
        .as_object()?
        .keys()
        .any(|k| !matches!(k.as_str(), "name" | "services" | "version" | "volumes"))
    {
        return None;
    }
    if doc["services"].as_object()?.keys().any(|key| !word(key)) {
        return None;
    }
    let profiles = profiles(&doc["services"], requested)?;
    let layers = config::preflight_env_names(
        project,
        primary.as_deref(),
        &cfg,
        doc["services"].as_object()?.keys().map(String::as_str),
    )?;
    let binding = layers.binding?;
    for (name, service) in doc["services"].as_object_mut()? {
        super::environment::normalize(service, layers.keys.get(name))?;
    }
    if serde_json::to_vec(&doc).ok()?.len() > LIMIT {
        return None;
    }
    let managed = layers.keys.into_keys().collect();
    Some(Input {
        managed,
        binding,
        file,
        doc,
        profiles,
    })
}

pub(crate) fn review(
    project: &Project,
    home: &Path,
    expected: &str,
    requested: Option<&str>,
) -> Option<Vec<RuntimeFinding>> {
    let candidate = Candidate::discover_installed(home).ok()?;
    let selected = input(project, expected, requested)?;
    let Input {
        file,
        doc,
        profiles,
        managed,
        ..
    } = &selected;
    let plan = project::plan(
        &candidate,
        PlanOptions {
            project: &project.root,
            branch: None,
            compose_file: file,
            profiles,
        },
    )
    .ok()?
    .plan;
    if plan.compose_sha256 != expected {
        return None;
    }
    let bytes = serde_json::to_vec(doc).ok()?;
    let mut report = project::plan_normalized(
        &candidate,
        NormalizedComposeOptions {
            project: &project.root,
            branch: None,
            expected_namespace: &plan.namespace,
            compose_file: file,
            expected_compose_sha256: expected,
            compose_bytes: &bytes,
            profiles,
        },
    )
    .ok()?;
    project::review_start_delivery(&mut report, managed).ok()?;
    if report.plan.original_compose_sha256.as_deref() != Some(expected)
        || report.plan.namespace != plan.namespace
    {
        return None;
    }
    let mut blockers = Vec::new();
    for diagnostic in &report.plan.diagnostics {
        if diagnostic.code != "privileged_service" || diagnostic.severity != "error" {
            return None;
        }
        let service = diagnostic.field.strip_prefix("services.")?;
        if !word(service) || !report.plan.services.contains_key(service) {
            return None;
        }
        blockers.push(RuntimeFinding::Privileged {
            service: service.to_owned(),
            field: format!("{}.privileged", diagnostic.field),
        });
    }
    if !report.plan.enrollment_compatible && blockers.is_empty()
        || report
            .start_refusals
            .iter()
            .any(|e| blockers.is_empty() || e.code != "graph_incompatible")
    {
        return None;
    }
    selected.restart_notices(&mut blockers, |name| {
        Some(report.plan.services.get(name)?.active)
    })?;
    (project.unchanged() && input(project, expected, requested)? == selected).then_some(blockers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved::direct::tests::fixture;
    #[test]
    fn managed_review_binds_the_selected_layer_and_keeps_the_values_out_of_the_plan() {
        let (_base, p, home) = fixture();
        let raw = "services:\n  web:\n    image: busybox:1.37\n    environment: [APP_MODE, 'KEEP=yes']\n    restart: on-failure:3\n  api:\n    image: busybox:1.37\n    restart: always\n    profiles: [optional]\n";
        std::fs::write(p.dir.join("docker-compose.yml"), raw).unwrap();
        let file = p.dir.join("hack.env.default.yaml");
        let layer = "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    APP_MODE: fixture\n";
        std::fs::write(&file, layer).unwrap();
        let digest = format!("{:x}", Hex(Sha256::digest(raw)));
        let select = || input(&p, &digest, Some("unselected"));
        let first = select().unwrap();
        assert_eq!(first.managed, ["api", "web"]);
        assert_eq!(
            first.doc["services"]["web"]["environment"],
            serde_json::json!({"APP_MODE":null,"KEEP":"yes"})
        );
        assert!(!first.doc.to_string().contains("fixture"));
        let notices = review(&p, &home, &digest, None).unwrap();
        assert!(
            matches!(&notices[..], [RuntimeFinding::PrivateRestart { service, field, policy }] if service=="web" && field=="services.web.restart" && policy=="on-failure:3")
        );
        std::fs::write(&file, layer.replace("fixture", "updated")).unwrap();
        let second = select().unwrap();
        assert!(first != second);
        assert_eq!(first.doc, second.doc);
        std::fs::write(&file, layer.replace("fixture", "{secure: fixture}")).unwrap();
        assert!(select().is_none());
        assert!(!home.join(".hack-local").exists());
    }

    #[test]
    fn preflight_runs_static_admission_without_creating_state_or_accepting_drift() {
        let (_base, p, home) = fixture();
        let file = p.dir.join("docker-compose.yml");
        let check = |text: &str| {
            std::fs::write(&file, text).unwrap();
            review(
                &p,
                &home,
                &format!("{:x}", Hex(Sha256::digest(text))),
                Some("*"),
            )
        };
        let valid = "services:\n  web: {image: busybox:1.37}\n";
        assert!(check(valid).unwrap().is_empty());
        let static_inputs = "services:\n  db:\n    image: busybox:1.37\n    ports: ['127.0.0.1:8787:8787']\n    environment: {APP_MODE: test, COUNT: 3, VERBOSE: false}\n    stop_grace_period: 2s\n    volumes: ['db-data:/var/lib/data']\nvolumes:\n  db-data: {}\n";
        assert!(check(static_inputs).unwrap().is_empty());
        for field in [
            "environment: [FROM_SHELL]",
            "environment: {FROM_SHELL: null}",
            "environment: ['A=1', 'A=2']",
            r#"environment: {A: "\u0024NAME"}"#,
            "volumes: ['unknown:/data']",
            "volumes: [{type: bind, source: .., target: /data}]",
        ] {
            assert!(
                check(&format!(
                    "services:\n  db:\n    image: busybox:1.37\n    {field}\n"
                ))
                .is_none(),
                "{field}"
            );
        }
        assert!(
            check(&static_inputs.replace("db-data: {}", "db-data: {external: true}")).is_none()
        );
        let blocked =
            check("services:\n  api.v1: {image: busybox:1.37, privileged: true}\n").unwrap();
        assert_eq!(blocked.len(), 1);
        assert!(
            matches!(&blocked[0],RuntimeFinding::Privileged {service, field} if service=="api.v1" && field=="services.api.v1.privileged")
        );
        assert!(
            review(
                &p,
                &home,
                &format!("{:x}", Hex(Sha256::digest(valid))),
                None
            )
            .is_none()
        );
        assert!(
            check("services:\n  web: {image: busybox, volumes: ['../src:/work:ro']}\n").is_none()
        );
        assert!(check("services:\n  web: {image: busybox, env_file: vars.env}\n").is_none());
        assert!(check("services:\n  web: {image: '$IMAGE'}\n").is_none());
        assert!(!home.join(".hack-local").exists());
    }
}
