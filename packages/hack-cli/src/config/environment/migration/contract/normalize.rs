//! Convert only settings owned by legacy environment migration. Retain
//! the encrypted store pointer until its separate retirement workflow.
use super::*;
// Use an ordered mapping for the JSON document, including user-defined keys.
use serde_yaml_ng::{Mapping as Map, Value};

pub(super) fn project(raw: &str) -> Outcome<Option<String>> {
    let settings: Value = serde_json::from_str(raw).map_err(|_| Failure::Transfer)?;
    let mut cfg = settings.as_mapping().ok_or(Failure::Transfer)?.clone();
    let default = cfg.shift_remove("defaultEnvConfig");
    let mut env = cfg.shift_remove("env");
    let control = cfg.shift_remove("controlPlane");
    let mut changed = default.is_some();
    if let Some(name) = default
        .as_ref()
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let mut options = env
            .as_ref()
            .and_then(Value::as_mapping)
            .cloned()
            .unwrap_or_default();
        options.insert("defaultOverlay".into(), Value::String(name.into()));
        env = Some(Value::Mapping(options));
    }
    if let Some(value) = env {
        cfg.insert("env".into(), value);
    }
    if let Some(mut control) = control.as_ref().and_then(Value::as_mapping).cloned() {
        if let Some(raw) = control.shift_remove("secrets")
            && let Some(old) = raw.as_mapping()
        {
            let mut secrets = Map::new();
            if old.get("allowEnvAuthRefs").and_then(Value::as_bool) == Some(false) {
                secrets.insert("allowEnvAuthRefs".into(), Value::Bool(false));
            }
            if let Some(backend @ ("encrypted_file" | "cloud")) =
                old.get("backend").and_then(Value::as_str)
            {
                secrets.insert("backend".into(), Value::String(backend.into()));
            }
            if let Some(file) = old.get("encryptedFile").filter(|v| v.is_mapping()) {
                secrets.insert("encryptedFile".into(), file.clone());
            }
            if old.contains_key("cloud") {
                return Err(Failure::Transfer);
            }
            changed |= old.contains_key("storePlaintextInBackend")
                || old.get("encryptedFile").is_some_and(|v| !v.is_mapping())
                || old.get("allowEnvAuthRefs") == Some(&Value::Bool(true));
            if !secrets.is_empty() {
                control.insert("secrets".into(), Value::Mapping(secrets));
            }
        }
        if !control.is_empty() {
            cfg.insert("controlPlane".into(), Value::Mapping(control));
        }
    }
    if !changed {
        return Ok(None);
    }
    let mut raw = serde_json::to_string_pretty(&cfg).map_err(|_| refuse())?;
    raw.push('\n');
    Ok(Some(raw))
}
