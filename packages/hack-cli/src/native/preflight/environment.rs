//! Count notices without returning service values or reading providers.
//! Unknown source precedence stays with the full environment resolver.
use super::{Issue, Notice};
use crate::{config, inputs, project::Project, settings};
use serde_json::Value;
use std::{collections::BTreeSet, env, path::Path};

fn identity(key: &str) -> bool {
    !key.is_empty()
        && !key.as_bytes()[0].is_ascii_digit()
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
/// Match Compose normalization without opening a provider or reading the
/// shell. When a managed key shadows a literal, only a null placeholder
/// belongs in the runtime request. Bare unmanaged names need a lookup.
pub(super) fn normalize(service: &mut Value, managed: Option<&BTreeSet<String>>) -> Option<()> {
    let mut map = serde_json::Map::new();
    match service.get("environment") {
        None => (),
        Some(Value::Object(values)) => {
            for (key, value) in values {
                let private = managed.is_some_and(|m| m.contains(key));
                if !identity(key)
                    || !(private
                        || value.is_string()
                        || value.is_boolean()
                        || value
                            .as_i64()
                            .is_some_and(|n| n.unsigned_abs() < (1_u64 << 53)))
                {
                    return None;
                }
                if managed.is_some() && !private {
                    map.insert(key.clone(), value.clone());
                }
            }
        }
        Some(Value::Array(list)) => {
            for item in list {
                let pair = item.as_str()?;
                let (key, value) = pair
                    .split_once('=')
                    .map_or((pair, None), |(key, value)| (key, Some(value)));
                if !identity(key) || map.contains_key(key) {
                    return None;
                }
                let value = if managed.is_some_and(|m| m.contains(key)) {
                    Value::Null
                } else {
                    Value::String(value?.to_owned())
                };
                map.insert(key.to_owned(), value);
            }
        }
        _ => return None,
    }
    if let Some(keys) = managed {
        for key in keys {
            map.insert(key.clone(), Value::Null);
        }
        service
            .as_object_mut()?
            .insert("environment".into(), Value::Object(map));
    }
    Some(())
}

fn missing(key: &str, names: &BTreeSet<String>) -> Option<usize> {
    if !identity(key) {
        return None;
    }
    if names.contains(key) {
        return Some(0);
    }
    let readable = key != "COMPOSE_PROJECT_NAME"
        && !["HACK_", "AWS_", "GOOGLE_", "CLOUDSDK_"]
            .iter()
            .any(|p| key.starts_with(p));
    Some(usize::from(readable && env::var_os(key).is_none()))
}
// Only presence contributes to a missing-variable notice. Leave nested
// expressions and required-value diagnostics to the delivery resolver.
fn notices(
    raw: Option<&str>,
    key: &str,
    automatic: bool,
    names: &BTreeSet<String>,
) -> Option<usize> {
    if names.contains(key) {
        return Some(0);
    }
    let Some(mut text) = raw else {
        return if automatic { None } else { missing(key, names) };
    };
    if !text.contains('$') {
        return Some(0);
    }
    if automatic {
        return None;
    }
    let mut count = 0;
    while let Some((_, rest)) = text.split_once('$') {
        if let Some(next) = rest.strip_prefix('$') {
            text = next;
            continue;
        }
        if let Some(template) = rest.strip_prefix('{') {
            let (expression, next) = template.split_once('}')?;
            if let Some((name, default)) = expression
                .split_once(":-")
                .or_else(|| expression.split_once('-'))
            {
                if !identity(name) || default.contains('$') {
                    return None;
                }
            } else {
                count += missing(expression, names)?
            }
            text = next;
        } else {
            let bytes = rest
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                .count();
            if bytes > 0 && !rest.as_bytes()[0].is_ascii_digit() {
                count += missing(&rest[..bytes], names)?;
            }
            text = &rest[bytes..];
        }
    }
    Some(count)
}

fn service(
    service: &str,
    value: &Value,
    automatic: bool,
    names: &BTreeSet<String>,
    found: &mut Vec<Notice>,
    repeat_bytes: &mut usize,
) -> Option<Result<(), Issue>> {
    if value.is_null() {
        return Some(Ok(()));
    }
    let mut add = |key: &str, raw: Option<&str>| -> Option<()> {
        let n = notices(raw, key, automatic, names)?;
        if n == 0 {
            return Some(());
        }
        if !super::word(service) {
            return None;
        }
        // Compose reports every missing occurrence, including repeats. Bound
        // copies of the destination labels across the whole document so a
        // long key followed by many short references cannot grow quadratically.
        let extra = (n - 1).checked_mul(service.len() + key.len())?;
        *repeat_bytes = repeat_bytes.checked_sub(extra)?;
        for _ in 0..n {
            found.push(Notice::Unresolved {
                service: service.into(),
                key: key.into(),
                unset: raw.is_none(),
            });
        }
        Some(())
    };
    if let Some(map) = value.as_object() {
        for (key, v) in map {
            if !identity(key) {
                return Some(Err(Issue::Other));
            }
            if v.is_number() || v.is_boolean() {
                continue;
            }
            if !v.is_string() && !v.is_null() {
                return Some(Err(Issue::NonScalar(service.into())));
            }
            add(key, v.as_str())?;
        }
    } else if let Some(items) = value.as_array() {
        let mut seen = BTreeSet::new();
        for value in items {
            let Some(s) = value.as_str() else {
                return Some(Err(Issue::Other));
            };
            let (key, value) = s.split_once('=').map_or((s, None), |(k, v)| (k, Some(v)));
            if !identity(key) {
                return Some(Err(Issue::Other));
            }
            if !seen.insert(key) {
                return Some(Err(Issue::Duplicate(service.into())));
            }
            add(key, value)?;
        }
    } else {
        return Some(Err(Issue::Other));
    }
    Some(Ok(()))
}

fn check_file(item: &Value, dir: &Path, active: bool, service: &str) -> Option<Result<(), Issue>> {
    let (path, required) = if let Some(p) = item.as_str() {
        (p, true)
    } else {
        let Some(obj) = item.as_object() else {
            return Some(Err(Issue::FileSyntax(service.into())));
        };
        if obj
            .keys()
            .any(|k| !matches!(k.as_str(), "path" | "required" | "format"))
            || obj.get("required").is_some_and(|r| !r.is_boolean())
            || obj.get("format").is_some_and(|v| v != "" && v != "raw")
        {
            return Some(Err(Issue::FileSyntax(service.into())));
        }
        (item["path"].as_str()?, item["required"] != false)
    };
    if !active {
        return Some(Ok(()));
    }
    // Only fixed relative names can enter a diagnostic. Never interpolate
    // a service value or report an untrusted path through this interface.
    let normal = Path::new(path).components().all(|c| {
        matches!(
            c,
            std::path::Component::Normal(_) | std::path::Component::CurDir
        )
    });
    if !normal
        || !(1..=512).contains(&path.len())
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"./_-".contains(&b))
        || !inputs::absent(&dir.join(path))
    {
        return None;
    }
    Some(if required {
        Err(Issue::MissingFile {
            service: service.into(),
            path: path.into(),
        })
    } else {
        Ok(())
    })
}
fn layer_files(dir: &Path) -> Option<()> {
    if let Some(text) = inputs::document(&dir.join("hack.env.json"))? {
        let doc: Value = serde_json::from_str(&text).ok()?;
        if doc.as_object()?.iter().any(|(k, v)| {
            !(k == "version" && v == 1
                || k == "variables" && v.as_object().is_some_and(|m| m.is_empty()))
        }) {
            return None;
        }
    }
    Some(())
}

/// A missing required service file aborts input preparation. No warnings
/// from a partially normalized environment reach the report.
pub(super) fn inspect(
    project: &Project,
    primary: Option<&Path>,
    cfg: &Value,
    services: &Value,
    profile: Option<&str>,
) -> Option<Result<Vec<Notice>, Issue>> {
    let (root, dir) = (&project.root, &project.dir);
    layer_files(dir)?;
    let automatic = !inputs::absent(&dir.join(".env"));
    let mut warnings = Vec::new();
    if !inputs::absent(&root.join(".env")) {
        warnings.push(Notice::Root);
    }
    let specs = services.as_object()?;
    if specs.values().any(|v| !v.is_object()) {
        return Some(Ok(Vec::new()));
    }
    let profiles = match profile {
        Some(raw) if raw.split(',').any(|p| !settings::trim(p).is_empty()) => raw.to_owned(),
        _ => settings::var("COMPOSE_PROFILES")?,
    };
    let managed =
        config::preflight_env_names(project, primary, cfg, specs.keys().map(String::as_str))?;
    let empty = BTreeSet::new();
    let mut repeat_bytes = super::LIMIT;
    for (name, spec) in specs {
        if let Some(file) = spec.get("env_file") {
            let active = spec["profiles"].as_array().is_none_or(|names| {
                names.is_empty()
                    || profiles
                        .split(',')
                        .map(str::trim)
                        .any(|p| p == "*" || names.iter().any(|n| n == p))
            });
            let items = file
                .as_array()
                .map_or_else(|| std::slice::from_ref(file), Vec::as_slice);
            for item in items {
                if let Err(issue) = check_file(item, dir, active, name)? {
                    return Some(Err(issue));
                }
            }
        }
        if let Some(values) = spec.get("environment")
            && let Err(issue) = service(
                name,
                values,
                automatic,
                managed.keys.get(name).unwrap_or(&empty),
                &mut warnings,
                &mut repeat_bytes,
            )?
        {
            return Some(Err(issue));
        }
    }
    Some(Ok(warnings))
}
