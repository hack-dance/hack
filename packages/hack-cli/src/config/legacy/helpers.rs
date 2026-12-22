use super::{integer, port, variable};
use serde_json::Value;
use std::collections::BTreeSet;

const KEYS: [&str; 10] = [
    "name",
    "enabled",
    "command",
    "cwd",
    "port",
    "identityPath",
    "upstream",
    "upstreamEnv",
    "env",
    "readyTimeoutMs",
];

fn helper<'a>(value: &'a Value, at: &str) -> Result<(&'a str, u32), String> {
    let Some(map) = value.as_object() else {
        return Err(format!("{at} must be an object."));
    };
    if let Some(key) = map.keys().find(|k| !KEYS.contains(&k.as_str())) {
        return Err(format!("{at} has unknown key \"{key}\"."));
    }
    let Some(name) = value["name"].as_str().filter(|n| {
        n.len() <= 128
            && n.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && n.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    }) else {
        return Err(format!(
            "{at}.name must match [A-Za-z0-9][A-Za-z0-9_.-]{{0,127}}."
        ));
    };
    if !value["command"].as_array().is_some_and(|a| {
        !a.is_empty()
            && a.iter()
                .all(|item| item.as_str().is_some_and(|s| !s.is_empty()))
    }) {
        return Err(format!(
            "{at}.command must be a non-empty array of non-empty strings (argv, not a shell string)."
        ));
    }
    let Some(port) = port(&value["port"]) else {
        return Err(format!("{at}.port must be an integer from 1 to 65535."));
    };
    if value.get("enabled").is_some_and(|v| !v.is_boolean()) {
        return Err(format!("{at}.enabled must be a boolean."));
    }
    if value.get("cwd").is_some_and(|v| {
        v.as_str()
            .is_none_or(|s| crate::settings::trim(s).is_empty())
    }) {
        return Err(format!("{at}.cwd must be a non-empty string."));
    }
    if !value["identityPath"].is_null()
        && !value["identityPath"]
            .as_str()
            .is_some_and(|s| s.starts_with('/'))
    {
        return Err(format!("{at}.identityPath must be an absolute path."));
    }
    match (value.get("upstream"), value.get("upstreamEnv")) {
        (Some(v), None) => {
            if v.as_str().is_none_or(str::is_empty) {
                return Err(format!("{at}.upstream must be a non-empty string."));
            }
        }
        (None, Some(v)) => {
            if !v.as_str().is_some_and(variable) {
                return Err(format!(
                    "{at}.upstreamEnv must be an environment variable name."
                ));
            }
        }
        _ => {
            return Err(format!(
                "{at} needs exactly one of upstream and upstreamEnv."
            ));
        }
    }
    let mut seen = BTreeSet::new();
    if !value["env"].is_null()
        && !value["env"].as_array().is_some_and(|a| {
            a.iter().all(|e| {
                e.as_str()
                    .is_some_and(|key| variable(key) && seen.insert(key))
            })
        })
    {
        return Err(format!(
            "{at}.env must be an array of unique environment variable names."
        ));
    }
    if !value["readyTimeoutMs"].is_null() && integer(&value["readyTimeoutMs"], 600_000).is_none() {
        return Err(format!(
            "{at}.readyTimeoutMs must be an integer from 1 to 600000."
        ));
    }
    Ok((name, port))
}
pub(crate) fn validate(value: &Value, errors: &mut Vec<String>) {
    let Some(list) = value.as_array() else {
        errors.push("lifecycle.sharedHelpers must be an array.".into());
        return;
    };
    let mut names = BTreeSet::new();
    let mut ports = BTreeSet::new();
    for (index, entry) in list.iter().enumerate() {
        let at = format!("lifecycle.sharedHelpers[{index}]");
        match helper(entry, &at) {
            Err(message) => errors.push(message),
            Ok((name, _)) if names.contains(name) => {
                errors.push(format!("{at}.name duplicates \"{name}\"."))
            }
            Ok((_, port)) if ports.contains(&port) => {
                errors.push(format!("{at}.port duplicates {port}."))
            }
            Ok((name, port)) => {
                names.insert(name);
                ports.insert(port);
            }
        }
    }
}
