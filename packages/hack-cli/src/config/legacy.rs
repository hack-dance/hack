//! Project-aware inspection of Compose settings. Unlike authored documents,
//! this format has no service compilation step. Validation never evaluates
//! commands, expands values, authenticates, or contacts the container engine.
pub(crate) mod helpers;
pub(crate) mod prerequisites;
use super::{Invocation, output, settings};
use crate::{
    inputs::{self, Format},
    project::Project,
};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeSet, io, path::Path, process::ExitCode};

// Migration can leave the previous store address for cleanup. Observation
// never opens it. Execution checks the selected layers and other file inputs.
fn retained_store(store: &Value) -> Option<()> {
    if store.get("backend")?.as_str()? != "encrypted_file" {
        return None;
    }
    for (name, value) in store.as_object()? {
        match name.as_str() {
            "backend" => (),
            "allowEnvAuthRefs" if value == false => (),
            "encryptedFile" => {
                for (field, path) in value.as_object()? {
                    let path = path.as_str()?;
                    if !matches!(field.as_str(), "path" | "keyPath")
                        || settings::trim(path).is_empty()
                        || path.chars().any(char::is_control)
                    {
                        return None;
                    }
                }
            }
            _ => return None,
        }
    }
    Some(())
}

/// Check the declaration even on shutdown, which uses the original
/// Compose file and does not require the mounts to still exist.
pub(crate) fn local_project(config: &Value) -> Option<()> {
    local_owner(config)?;
    if let Some(entries) = config.get("localDirectories") {
        directories(entries).then_some(())?;
    }
    Some(())
}

fn local_owner(config: &Value) -> Option<()> {
    if let Some(owner) = config.get("ownership") {
        owner
            .as_object()?
            .iter()
            .all(|(k, v)| k == "mode" && v == "local")
            .then_some(())?;
    }
    Some(())
}

/// Validate the declaration without reading the checkout. Listings stop
/// here. A Direct VM launch must separately resolve every directory mount.
pub(crate) fn local_integrations(config: &Value) -> Option<()> {
    local_project(config)?;
    if let Some(control) = config.get("controlPlane") {
        super::local_control(control)?;
        if let Some(store) = control.get("secrets") {
            retained_store(store)?;
        }
    }
    if let Some(oauth) = config.get("oauth") {
        oauth
            .as_object()?
            .iter()
            .all(|(k, v)| match k.as_str() {
                "enabled" => v.as_bool() == Some(false),
                "tld" => v.is_string(),
                _ => false,
            })
            .then_some(())?;
    }
    Some(())
}

pub(crate) const UNSUPPORTED: &str = "Project-aware native validation requires an exact native input family: a project root with .hack/hack.project.json, or .hack/hack.config.json with schema_version. For a legacy Compose project, preview its native conversion with `hack config import --dry-run --path <project root>`; values omitted.";

#[derive(PartialEq, Debug)]
pub(crate) enum Family {
    Absent,
    Native,
    Conflict,
    Compose(Project),
}

/// Inspect only this root. A named registration cannot silently fall through
/// to its parent when its inputs disappear.
pub(crate) fn inspect_root(root: &Path) -> Option<Format> {
    let dir = root.join(".hack");
    if !inputs::absent(&dir.join(".internal/legacy-compose-adoption-v1")) {
        return None;
    }
    let path = dir.join("hack.config.json");
    let marked = if inputs::absent(&path) {
        false
    } else {
        let raw = inputs::document(&path)??;
        serde_json::from_str::<Value>(&raw).is_ok_and(|v| v.get("schema_version").is_some())
    };
    inputs::format_at(root, marked)
}

/// Prefer the nearest .hack Compose project to a nested .dev fallback.
/// A native or conflicting boundary ends discovery, even above a fallback.
pub(crate) fn discover(start: &Path) -> Option<Family> {
    let mut fallback = None;
    for root in start.ancestors() {
        let dir = root.join(".hack");
        match inspect_root(root)? {
            Format::Native => return Some(fallback.unwrap_or(Family::Native)),
            Format::Conflict => return Some(fallback.unwrap_or(Family::Conflict)),
            Format::Legacy => (),
        }
        if inputs::present(&dir.join("docker-compose.yml"))? {
            return Some(Family::Compose(Project::exact(root, &dir)?));
        }
        let old = root.join(".dev");
        if fallback.is_none() && inputs::present(&old.join("docker-compose.yml"))? {
            fallback = Some(Family::Compose(Project::exact(root, &old)?));
        }
    }
    Some(fallback.unwrap_or(Family::Absent))
}

pub(crate) struct Issue {
    pub code: &'static str,
    pub message: String,
}
impl Issue {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    fn invalid(message: impl Into<String>) -> Self {
        Self::new("E_CONFIG_INVALID", message)
    }
}

fn invalid_json(error: serde_json::Error) -> Issue {
    // Parser diagnostics can include the unexpected token. Map known
    // structural failures and never print text from a malformed document.
    let reason = error.to_string();
    let message = match reason.split(" at line").next().unwrap_or("") {
        "EOF while parsing an object" => "Expected '}'",
        "EOF while parsing a string" => "Unterminated string",
        "EOF while parsing a list" => "Expected ']'",
        "key must be a string" | "trailing comma" => "Property name must be a string literal",
        _ if error.is_eof() => "Unexpected EOF",
        _ => "Invalid JSON",
    };
    Issue::invalid(format!("JSON Parse error: {message}"))
}

pub(crate) fn read(dir: &Path) -> Option<Result<Value, Issue>> {
    if let Some(text) = inputs::document(&dir.join("hack.config.json"))? {
        Some(serde_json::from_str(&text).map_err(invalid_json))
    } else if let Some(text) = inputs::document(&dir.join("hack.toml"))? {
        Some(toml::from_str(&text).map_err(|_| Issue::invalid("Invalid TOML")))
    } else {
        Some(Ok(serde_json::json!({})))
    }
}

pub(super) fn inspect(cmd: &Invocation) -> Option<Option<io::Result<ExitCode>>> {
    let start = settings::absolute(Path::new(cmd.value("path").unwrap_or(".")))?;
    let machine = cmd.flag("json");
    let report = |code: &str, message: &str| Some(Some(super::error(machine, code, message, &[])));
    match discover(&start)? {
        Family::Native => Some(None),
        Family::Conflict => report("E_NATIVE_PROJECT_CONFLICT", inputs::CONFLICT),
        Family::Compose(project) if cmd.path == "config validate" => {
            let result = read(&project.dir)?.and_then(|v| validate(&v));
            if discover(&start)? != Family::Compose(project) {
                return None;
            }
            if let Err(issue) = result {
                return report(issue.code, &issue.message);
            }
            let text = if machine {
                r#"{"transport_version":1,"ok":true,"kind":"compose"}"#
            } else {
                "Compose project configuration is valid."
            };
            Some(Some(output::text(text).map(|()| ExitCode::SUCCESS)))
        }
        Family::Absent | Family::Compose(_) => report("E_NATIVE_PROJECT_UNSUPPORTED", UNSUPPORTED),
    }
}

#[derive(Serialize)]
pub(crate) struct Ownership {
    pub mode: &'static str,
    pub owner_type: &'static str,
    pub owner_id: Option<String>,
    pub managed_by: &'static str,
}

fn ownership(config: &Value) -> Result<Ownership, &'static str> {
    let local = Ownership {
        mode: "local",
        owner_type: "user",
        owner_id: None,
        managed_by: "local",
    };
    let Some(v) = config.get("ownership") else {
        return Ok(local);
    };
    if !v.is_object() {
        return Err("Project ownership must be an object.");
    }
    match v.get("mode") {
        None if v.get("owner_type").is_some() || v.get("owner_id").is_some() => {
            return Err(
                "Project ownership.mode is required when ownership.owner_type or ownership.owner_id is set.",
            );
        }
        None => return Ok(local),
        Some(mode) if mode == "local" => return Ok(local),
        Some(mode) if mode == "shared" => (),
        _ => return Err("Project ownership.mode must be 'local' or 'shared'."),
    }
    let owner_type = match v["owner_type"].as_str() {
        Some("team") => "team",
        Some("organization") => "organization",
        Some("user") => {
            return Err("Project shared ownership.owner_type must be 'team' or 'organization'.");
        }
        _ => return Err("Project ownership.owner_type must be 'user', 'team', or 'organization'."),
    };
    let id = &v["owner_id"];
    if !id.is_null() && !id.is_string() {
        return Err("Project ownership.owner_id must be a string when provided.");
    }
    let id = id
        .as_str()
        .map(settings::trim)
        .filter(|s| !s.is_empty())
        .ok_or("Project shared ownership.owner_id must be a non-empty string.")?;
    Ok(Ownership {
        mode: "shared",
        owner_type,
        owner_id: Some(id.into()),
        managed_by: "broker",
    })
}

pub(crate) fn directories(value: &Value) -> bool {
    let Some(items) = value.as_array().filter(|a| a.len() <= 32) else {
        return false;
    };
    let mut paths = BTreeSet::new();
    for item in items {
        let Some(path) = item.as_str() else {
            return false;
        };
        if path.len() > 256
            || matches!(path.split('/').next(), Some(".git" | ".hack"))
            || path.split('/').any(|s| {
                s.is_empty()
                    || s.len() > 128
                    || matches!(s, "." | "..")
                    || !s
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._@+-".contains(&c))
            })
            || !paths.insert(path)
        {
            return false;
        }
    }
    !paths
        .iter()
        .any(|p| p.match_indices('/').any(|(n, _)| paths.contains(&p[..n])))
}

fn variable(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_alphabetic() || b == b'_' || i != 0 && b.is_ascii_digit())
}
fn integer(v: &Value, limit: u32) -> Option<u32> {
    let n = v.as_f64()?;
    (n.fract() == 0.0 && (1.0..=f64::from(limit)).contains(&n)).then_some(n as u32)
}
fn port(v: &Value) -> Option<u32> {
    integer(v, 65535)
}

pub(crate) fn validate(cfg: &Value) -> Result<Ownership, Issue> {
    if !cfg.is_object() {
        return Err(Issue::invalid("Project config root must be an object."));
    }
    prerequisites::validate(cfg)?;
    let mut errors = Vec::<String>::new();
    for (value, keys, label) in [
        (
            cfg,
            ["defaultEnvConfig", "default_env_config"],
            "defaultEnvConfig/default_env_config",
        ),
        (
            &cfg["env"],
            ["defaultOverlay", "default_overlay"],
            "env.defaultOverlay/default_overlay",
        ),
    ] {
        if let Some(s) = keys
            .iter()
            .find_map(|key| value.get(key).and_then(Value::as_str))
            && !s.is_empty()
            && !s.to_lowercase().bytes().any(|b| b.is_ascii_alphanumeric())
        {
            errors.push(format!("Project {label} must be a non-empty env name."));
        }
    }
    let ownership = ownership(cfg);
    if let Err(message) = &ownership {
        errors.push((*message).into());
    }
    if let Some(prefer) = cfg.pointer("/open/prefer")
        && !prefer.as_str().is_some_and(|s| {
            matches!(
                settings::trim(s).to_ascii_lowercase().as_str(),
                "auto" | "alias" | "dev"
            )
        })
    {
        errors.push("Project open.prefer must be 'auto', 'alias', or 'dev'.".into());
    }
    if let Some(shared) = cfg.pointer("/lifecycle/sharedHelpers") {
        helpers::validate(shared, &mut errors);
    }
    if cfg
        .pointer("/lifecycle/runner")
        .is_some_and(|v| v != "mux" && v != "supervisor")
    {
        errors.push(
            "Invalid lifecycle.runner; expected \"mux\" or \"supervisor\". Values omitted.".into(),
        );
    }
    if cfg.get("runtime").is_some_and(|r| {
        !r.is_object()
            || r.get("engine")
                .is_some_and(|v| v != "native" && v != "compose")
    }) {
        errors.push("Project runtime.engine must be compose or native.".into());
    }
    if cfg.get("localDirectories").is_some_and(|v| !directories(v)) {
        errors.push("Project localDirectories must be a list of up to 32 distinct paths relative to the project root (no '..', no leading or trailing '/', not inside .git or .hack), none inside another.".into());
    }
    if errors.is_empty() {
        ownership.map_err(Issue::invalid)
    } else {
        Err(Issue::invalid(errors.join(" ")))
    }
}
