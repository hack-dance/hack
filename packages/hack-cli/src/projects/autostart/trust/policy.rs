//! Static login policy. Read authored inputs without running Compose,
//! interpolating host values or resolving any environment provider.
mod files;
mod mounts;
use crate::{inputs, project::Project, projects::autostart::model::Model, settings};
use files::Inputs;
use serde_json::Value;
use std::{path::Path, sync::atomic::AtomicUsize};

pub type Reason = &'static str;
type Check<T = ()> = Result<T, Reason>;
const MANUAL: Reason = "compose_inputs_require_manual_start";
const HOST: Reason = "host_commands_require_manual_start";
const PROVIDER: Reason = "command_provider_requires_manual_start";
const NATIVE: Reason = "native_unsupported";
const ADOPTED: Reason = "adopted_project_requires_manual_start";

pub fn manual(reason: &str) -> bool {
    matches!(
        reason,
        MANUAL
            | HOST
            | PROVIDER
            | ADOPTED
            | "image_build_requires_manual_start"
            | "image_requires_manual_start"
            | "env_file_requires_manual_start"
            | "pending_env_migration"
    )
}

fn present(value: &Value) -> bool {
    match value {
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
        Value::Null => false,
        _ => true,
    }
}
fn host(doc: &Value) -> bool {
    let life = &doc["lifecycle"];
    present(&doc["startup"])
        || present(&doc["requires"])
        || !life.is_object() && present(life)
        || life.get("runner").is_some_and(|v| v != "mux")
        || ["up", "down", "processes", "sharedHelpers"]
            .iter()
            .any(|name| present(&life[name]))
}
fn providers(doc: &Value) -> bool {
    let secrets = &doc["controlPlane"]["secrets"];
    secrets
        .get("backend")
        .is_some_and(|v| v != "keychain" && v != "encrypted_file")
        || ["cloud", "command", "provider"]
            .iter()
            .any(|k| present(&secrets[k]))
        || ["command", "provider", "providers"]
            .iter()
            .any(|k| present(&doc["env"][k]))
        || present(&doc["secretsprovider"])
}
fn engine(doc: &Value) -> Check<Option<&str>> {
    match doc["runtime"].get("engine") {
        Some(value) => Ok(Some(
            value
                .as_str()
                .filter(|v| matches!(*v, "compose" | "native"))
                .ok_or(MANUAL)?,
        )),
        None => Ok(None),
    }
}
fn commands(service: &Value) -> bool {
    let labels = &service["labels"];
    const PREFIX: &str = "hack.dependencies.";
    if labels
        .as_object()
        .is_some_and(|m| m.keys().any(|key| key.starts_with(PREFIX)))
        || labels.as_array().is_some_and(|a| {
            a.iter()
                .any(|v| v.as_str().is_some_and(|s| s.starts_with(PREFIX)))
        })
    {
        return true;
    }
    let mut words = ["entrypoint", "command"]
        .into_iter()
        .flat_map(|k| match &service[k] {
            Value::Array(a) => a.as_slice(),
            other => std::slice::from_ref(other),
        })
        .filter_map(Value::as_str)
        .flat_map(str::split_whitespace)
        .peekable();
    while let Some(word) = words.next() {
        if ["bun", "npm", "pnpm", "yarn", "pip", "uv"]
            .iter()
            .any(|bin| word.eq_ignore_ascii_case(bin))
        {
            let mut next = words.clone();
            next.next_if(|s| s.eq_ignore_ascii_case("run"));
            if next.next().is_some_and(|s| {
                ["install", "ci", "sync"]
                    .iter()
                    .any(|op| s.eq_ignore_ascii_case(op))
            }) {
                return true;
            }
        }
    }
    false
}
fn compose(doc: &Value) -> Check {
    if doc.get("include").is_some() || !mounts::managed(doc) {
        return Err(MANUAL);
    }
    for service in doc["services"].as_object().ok_or(MANUAL)?.values() {
        if service.get("build").is_some() {
            return Err("image_build_requires_manual_start");
        }
        if service.get("extends").is_some() || service.get("env_file").is_some() {
            return Err(MANUAL);
        }
        if service.get("provider").is_some() {
            return Err(PROVIDER);
        }
        if commands(service) {
            return Err(HOST);
        }
    }
    Ok(())
}

fn layer(name: &str, text: &str) -> Check {
    if !name.ends_with(".yaml") {
        return if settings::trim(text).is_empty() {
            Ok(())
        } else {
            Err("pending_env_migration")
        };
    }
    let layer = files::yaml(text)?;
    if layer["secretsprovider"] != "project_key" {
        return Err(PROVIDER);
    }
    if layer["version"] != 1 && layer["version"] != 2 || !layer["values"].is_object() {
        return Err(MANUAL);
    }
    if ["providers", "provider", "command", "cloud"]
        .iter()
        .any(|k| present(&layer[k]))
    {
        return Err(PROVIDER);
    }
    for scope in layer["values"].as_object().ok_or(MANUAL)?.values() {
        for (key, value) in scope.as_object().ok_or(MANUAL)? {
            if !inputs::ordinary_env(key) {
                return Err(MANUAL);
            }
            if value.is_array()
                || value
                    .as_object()
                    .is_some_and(|v| v.len() != 1 || !value["secure"].is_string())
            {
                return Err(PROVIDER);
            }
        }
    }
    Ok(())
}

// A native document without a legacy Compose project cannot pass
// login discovery, regardless of the selected engine.
pub(in crate::projects::autostart) fn authored(row: &Value, signal: &AtomicUsize) -> Option<()> {
    let root = Path::new(row["repoRoot"].as_str()?);
    let dir = Path::new(row["projectDir"].as_str()?);
    if row["projectDirName"] != ".hack" || dir != root.join(".hack") {
        return None;
    }
    files::checkout(root, dir, signal)?;
    let project = Project::exact(root, dir)?;
    if !inputs::absent(&dir.join(".internal/legacy-compose-adoption-v1")) {
        return None;
    }
    let mut files = Inputs::new(signal);
    let marked = files.project(dir).ok()?.get("schema_version").is_some();
    if !matches!(inputs::format_at(root, marked)?, inputs::Format::Native) {
        return None;
    }
    files.finish().ok()?;
    project.unchanged().then_some(())
}

pub fn project(row: &Value, global: &Path, signal: &AtomicUsize) -> Check<Option<Model>> {
    let root = Path::new(row["repoRoot"].as_str().ok_or(MANUAL)?);
    let dir = Path::new(row["projectDir"].as_str().ok_or(MANUAL)?);
    files::checkout(root, dir, signal).ok_or("checkout_untrusted")?;
    if !inputs::absent(&root.join(".hack/.internal/legacy-compose-adoption-v1")) {
        return Err(ADOPTED);
    }
    if root.join(row["projectDirName"].as_str().ok_or(MANUAL)?) != dir {
        return Err(MANUAL);
    }
    let project = Project::exact(root, dir).ok_or(MANUAL)?;
    let mut files = Inputs::new(signal);
    let doc = files.project(dir)?;
    if host(&doc) {
        return Err(HOST);
    }
    let global = files.global(global)?;
    let project_engine = engine(&doc)?;
    let global_engine = engine(&global)?;
    let runtime = settings::var("HACK_RUNTIME_BACKEND").ok_or(MANUAL)?;
    if !matches!(runtime.as_str(), "" | "native" | "compose") {
        return Err(MANUAL);
    }
    if (!runtime.is_empty())
        .then_some(runtime.as_str())
        .or(project_engine)
        .or(global_engine)
        == Some("native")
        || !inputs::absent(&dir.join("hack.project.json"))
        || doc.get("schema_version").is_some()
    {
        return Err(NATIVE);
    }
    if providers(&doc) || providers(&global) {
        return Err(PROVIDER);
    }
    let text = files.read(&dir.join("docker-compose.yml"))?.ok_or(MANUAL)?;
    let model = files::yaml(&text)?;
    compose(&model)?;
    files.environment(root, false)?;
    files.environment(dir, true)?;
    files.finish()?;
    project.unchanged().then_some(()).ok_or(MANUAL)?;
    Ok(Model::read(&project, &doc, &model))
}
