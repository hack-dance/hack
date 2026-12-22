//! Static Compose build selection. The actual file walk, ignore rules and
//! image identity belong to the paired runtime, never the CLI or a shell.
use super::{Project, Value, active, sources};
use crate::{inputs, native::preflight, settings};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub(in crate::native::direct) type Builds = BTreeMap<String, Build>;

#[derive(PartialEq, Serialize)]
pub(in crate::native::direct) struct Build {
    context: String,
    dockerfile: String,
    target: Option<String>,
    args: Empty,
    policy: &'static str,
}

// Authored declarations come from the compiler, relative to the project
// root. The runtime derives its own paths and never accepts a path override.
pub(in crate::native::direct) fn authored_policy(
    graph: &crate::config::GraphPlan,
) -> Option<Option<&'static str>> {
    let mut policy = None;
    for w in graph.plan.services.values().chain(graph.plan.jobs.values()) {
        if let Some(_source) = &w.build {
            if !cfg!(direct_authored_builds)
                || std::env::var_os("HACK_NATIVE_BUILDS").is_some_and(|v| v == "0")
            {
                return None;
            }
            #[cfg(direct_authored_builds)]
            if !hack_runtime_core::project::native::builds::supported(_source) {
                return None;
            }
            policy = Some(
                if std::env::var_os("HACK_NATIVE_REBUILD").is_some_and(|v| v == "1") {
                    "rebuild"
                } else {
                    "missing"
                },
            );
        }
    }
    Some(policy)
}

impl Build {
    #[cfg(direct_authored)]
    pub(in crate::native::direct) fn authored(source: &hack_config_compiler::model::Build) -> Self {
        Self {
            context: source.context.clone(),
            dockerfile: source.dockerfile.clone(),
            target: source.target.clone(),
            args: Empty {},
            policy: "missing",
        }
    }

    pub(in crate::native::direct) fn bases(&self, project: &Project) -> Option<Vec<String>> {
        use hack_runtime_core::provider::image_build::{BuildRequest, Policy};
        BuildRequest {
            version: 1,
            project_root: project.root.clone(),
            branch: None,
            context: self.context.clone(),
            dockerfile: self.dockerfile.clone(),
            target: self.target.clone(),
            args: BTreeMap::new(),
            policy: Policy::Missing,
            timeout_seconds: None,
            image_policy_args: Vec::new(),
            image_tag_mode: Default::default(),
            command_base_pins: BTreeMap::new(),
            share_command_base_pins: false,
        }
        .bases()
        .ok()
    }
}

// Only empty build arguments are supported on this protocol. No project
// environment value or build argument can be placed on the request.
#[derive(PartialEq, Serialize)]
struct Empty {}

// The static review uses this identifier only for selected build services.
// The runtime must confirm support before receiving any build definition.
const SENTINEL: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

fn declaration(project: &Project, raw: &Value, rebuild: bool) -> Option<Build> {
    if let Some(args) = raw.get("args")
        && !(args.as_mapping().is_some_and(|m| m.is_empty())
            || args.as_sequence().is_some_and(|l| l.is_empty()))
    {
        return None;
    }
    let value = serde_json::to_value(raw).ok()?;
    let spec = preflight::build::admit(&project.root, &project.dir, &value)?;
    let file = settings::absolute(&spec.context.join(spec.dockerfile))?;
    if !file.starts_with(&spec.context) || file == spec.context {
        return None;
    }
    let context = spec.context.strip_prefix(&project.root).ok()?.to_str()?;
    Some(Build {
        context: if context.is_empty() { "." } else { context }.to_owned(),
        dockerfile: spec.dockerfile.to_owned(),
        target: spec.target.map(str::to_owned),
        args: Empty {},
        policy: if rebuild { "rebuild" } else { "missing" },
    })
}

// Match the Compose reader on case-insensitive filesystems. A non-ASCII
// component cannot prove that the source and build context are disjoint.
fn overlaps(context: &str, source: &Path) -> bool {
    let mut parts = source.iter();
    context == "."
        || Path::new(context).iter().all(|part| {
            parts.next().is_some_and(|other| {
                !part.is_ascii() || !other.is_ascii() || part.eq_ignore_ascii_case(other)
            })
        })
}

pub(super) fn select(
    project: &Project,
    home: &Path,
    doc: &Value,
    profiles: &[String],
    managed: &[PathBuf],
) -> Option<Builds> {
    let services = doc.get("services")?.as_mapping()?;
    let mut builds = Builds::new();
    for (name, service) in services {
        let Some(raw) = service.get("build") else {
            continue;
        };
        if service.get("image").is_some() {
            return None;
        }
        if !active(service.as_mapping()?, profiles)? {
            // Static admission still validates each declaration. Only active
            // services need a locally built image and an empty argument set.
            preflight::build::admit(
                &project.root,
                &project.dir,
                &serde_json::to_value(raw).ok()?,
            )?;
            continue;
        }
        if std::env::var_os("HACK_NATIVE_BUILDS").is_some_and(|v| v == "0") {
            return None;
        }
        let rebuild = std::env::var_os("HACK_NATIVE_REBUILD").is_some_and(|v| v == "1");
        builds.insert(
            name.as_str()?.to_owned(),
            declaration(project, raw, rebuild)?,
        );
    }
    if builds.is_empty() {
        return Some(builds);
    }

    // Include absent optional declarations, even on inactive services.
    // A later file must not silently become an image input.
    let mut paths = Vec::new();
    for service in services.values() {
        for spec in sources::specs(service.get("env_file"))? {
            paths.push(sources::location(project, home, spec.path)?);
        }
    }
    let automatic = project.dir.join(".env");
    if !paths.is_empty() || !inputs::absent(&automatic) {
        paths.push(automatic);
    }
    let ignored = project.root.join(".env");
    if !inputs::absent(&ignored) {
        paths.push(ignored);
    }
    for path in paths.iter().chain(managed) {
        if let Ok(relative) = path.strip_prefix(&project.root)
            && builds
                .values()
                .any(|item| overlaps(&item.context, relative))
        {
            return None;
        }
    }
    Some(builds)
}

pub(in crate::native::direct) fn pin(doc: &mut Value, builds: &Builds) -> Option<()> {
    let services = doc.get_mut("services")?.as_mapping_mut()?;
    for (name, build) in services {
        let service = build.as_mapping_mut()?;
        if builds.contains_key(name.as_str()?) {
            if service.contains_key("image") {
                return None;
            }
            // Preserve object order for the plan hash, as in the TS static review.
            service.shift_remove("build")?;
            service.insert("image".into(), SENTINEL.into());
        } else if service.get("image").and_then(Value::as_str) == Some(SENTINEL) {
            return None;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved::direct::tests::fixture;
    use serde_json::json;
    use sha2::{Digest, Sha256};

    fn service(fields: &str) -> Value {
        serde_yaml_ng::from_str(&format!("services:\n  api:\n    {fields}\n")).unwrap()
    }

    #[test]
    fn scalar_and_mapping_have_the_same_wire_bytes() {
        let (_fixture, project, home) = fixture();
        for fields in ["build: ../api", "build: {context: ../api}"] {
            let mut doc = service(fields);
            let builds = select(&project, &home, &doc, &[], &[]).unwrap();
            assert_eq!(
                serde_json::to_value(&builds).unwrap(),
                json!({
                    "api":{"context":"api","dockerfile":"Dockerfile","target":null,"args":{},"policy":"missing"}
                })
            );
            pin(&mut doc, &builds).unwrap();
            let bytes = serde_json::to_vec(&doc).unwrap();
            assert_eq!(
                format!("{:x}", hack_runtime_core::Hex(Sha256::digest(bytes))),
                "cd7848139b6dfd61dedd36ac963875523529812289ef0874215cc799d154d5b9"
            );
        }
    }

    #[test]
    fn context_is_project_relative_and_dockerfile_is_context_relative() {
        let (_fixture, project, home) = fixture();
        let doc = service("build: {args: [], dockerfile: images/api, target: api}");
        let builds = select(&project, &home, &doc, &[], &[]).unwrap();
        assert_eq!(builds["api"].context, ".hack");
        assert_eq!(builds["api"].target.as_deref(), Some("api"));
        assert_eq!(builds["api"].dockerfile, "images/api");
        let root = declaration(&project, &Value::String("..".into()), true).unwrap();
        assert_eq!((root.context.as_str(), root.policy), (".", "rebuild"));
        for raw in [
            "../../outside",
            "https://example.test/src",
            "git@example.test:src",
            "$SOURCE",
            "{context: ../api, dockerfile: ../outside}",
            "{args: [KEY=example]}",
            "{args: {KEY: 42}}",
            "{target: 'bad target'}",
            "{network: host}",
            "null",
        ] {
            assert!(
                select(
                    &project,
                    &home,
                    &service(&format!("build: {raw}")),
                    &[],
                    &[]
                )
                .is_none(),
                "{raw}"
            );
        }
        assert!(
            select(
                &project,
                &home,
                &service("image: busybox\n    build: ../api"),
                &[],
                &[]
            )
            .is_none()
        );
    }

    #[test]
    fn profiles_only_replace_selected_builds_preserving_public_field_order() {
        let (_fixture, project, home) = fixture();
        let mut doc: Value = serde_yaml_ng::from_str(
            "services:\n  api: {build: ../api, command: run, user: app}\n  worker: {profiles: [jobs], build: {args: [ARG=literal]}}\n"
        ).unwrap();
        assert!(select(&project, &home, &doc, &["jobs".to_owned()], &[]).is_none());
        let builds = select(&project, &home, &doc, &[], &[]).unwrap();
        pin(&mut doc, &builds).unwrap();
        assert_eq!(
            serde_json::to_string(&doc["services"]["api"]).unwrap(),
            format!(r#"{{"command":"run","user":"app","image":"{SENTINEL}"}}"#)
        );
        assert!(doc["services"]["worker"].get("build").is_some());
        let mut forged = service(&format!("image: '{SENTINEL}'"));
        assert!(pin(&mut forged, &Builds::new()).is_none());
    }

    #[test]
    fn absent_private_inputs_and_case_aliases_are_excluded_from_the_context() {
        let (_fixture, project, home) = fixture();
        let doc: Value = serde_yaml_ng::from_str(
            "services:\n  api: {build: ../api}\n  worker: {profiles: [jobs], image: busybox, env_file: [{path: ../API/local, required: false}]}\n"
        ).unwrap();
        assert!(select(&project, &home, &doc, &[], &[]).is_none());
        let clean = service("build: ../api");
        let managed = project.root.join("API/hack.env.yaml");
        assert!(select(&project, &home, &clean, &[], &[managed]).is_none());
        let adjacent = project.root.join("api-test/hack.env.yaml");
        assert!(select(&project, &home, &clean, &[], &[adjacent]).is_some());
        let root = service("build: ..");
        assert!(select(&project, &home, &root, &[], &[]).is_some());
        std::fs::write(project.root.join(".env"), b"").unwrap();
        assert!(select(&project, &home, &root, &[], &[]).is_none());
    }
}
