//! Static declarations in the selected Compose file. No Docker, DNS,
//! service actions, image pulls, runtime review or host setup.
use super::{Issue, Policy, build, word};
use serde_json::Value;
use std::{collections::BTreeSet, path::Path};

pub(super) fn external(value: &Value) -> bool {
    value["external"] == true || value["external"].is_object()
}
pub(super) fn networks(doc: &Value, policy: &Policy) -> (bool, bool) {
    let mut known = BTreeSet::new();
    let mut duplicate = false;
    let mut other = false;
    for (key, n) in doc["networks"].as_object().into_iter().flatten() {
        if !external(n) {
            continue;
        }
        let legacy = n["external"].get("name");
        let name = n.get("name").filter(|x| !x.is_null()).or(legacy);
        let id = name.map_or(Some(key.as_str()), Value::as_str);
        let hack = matches!(id, Some("hack-logging" | "hack-dev"))
            && n["external"]
                .as_object()
                .is_none_or(|o| o.keys().all(|k| k == "name"))
            && legacy.zip(n.get("name")).is_none_or(|(a, b)| a == b);
        if hack {
            duplicate |= !known.insert(id)
        } else if n["x-hack-isolated"] != true && !policy.isolated.contains(key) {
            other = true
        }
    }
    (duplicate, other)
}

pub(super) fn foreign_platform(name: &str, service: &Value, policy: &Policy) -> bool {
    let platform = &service["platform"];
    !(platform.is_null()
        || platform.as_str().is_some_and(|declared| {
            policy
                .guest
                .admits(declared, policy.emulated.contains(name))
        }))
}

fn label(name: &str, one_shot: bool) -> (bool, bool) {
    match name {
        "caddy" | "caddy.reverse_proxy" | "caddy.tls" => (true, true),
        "hack.dependencies.cache-volume"
        | "hack.dependencies.lockfiles"
        | "hack.dependencies.runtime-files"
        | "hack.dependencies.bootstrap" => (true, false),
        "hack.service.one-shot" => (one_shot, false),
        _ => (
            !name.starts_with("traefik")
                && !name.starts_with("caddy")
                && !matches!(name, "hack.dependencies" | "hack.service")
                && !name.starts_with("hack.dependencies.")
                && !name.starts_with("hack.service."),
            false,
        ),
    }
}
fn labels(service: &Value) -> (bool, bool) {
    let Some(l) = service.get("labels") else {
        return (true, false);
    };
    let (mut valid, mut route) = (true, false);
    let mut add = |name: &str, one_shot: bool| {
        let (ok, routed) = label(name, one_shot);
        valid &= ok;
        route |= routed;
    };
    if let Some(map) = l.as_object() {
        for (k, v) in map {
            add(k, v == "true")
        }
    } else if let Some(items) = l.as_array() {
        for item in items {
            let Some(s) = item.as_str() else {
                return (false, false);
            };
            let (k, v) = s.split_once('=').unwrap_or((s, ""));
            add(k, v == "true")
        }
    } else {
        return (false, false);
    }
    (valid, route)
}

pub(super) fn blockers(doc: &Value, root: &Path, dir: &Path, policy: &Policy) -> Vec<Issue> {
    let (duplicate, external_network) = networks(doc, policy);
    // Keep project-wide features in the public report order. Services are
    // sorted explicitly even if the YAML loader preserves insertion order.
    let mut features = Vec::new();
    let mut services = Vec::new();
    if external_network {
        features.push(Issue::ExternalNetwork);
    }
    if duplicate {
        features.push(Issue::Other);
    }
    if doc["volumes"]
        .as_object()
        .is_some_and(|map| map.values().any(external))
    {
        features.push(Issue::ExternalVolume);
    }
    let mut bad_name = false;
    let mut foreign_invalid = false;
    let mut foreign = Vec::new();
    let mut build_feature = false;
    let mut bad_service = false;
    let mut bridges = 0;
    let mut entries = doc["services"]
        .as_object()
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    entries.sort_by_key(|(key, _)| *key);
    for (name, service) in entries {
        let valid = word(name);
        if foreign_platform(name, service, policy) {
            if valid {
                foreign.push(Issue::ForeignPlatform(name.clone(), policy.guest))
            } else {
                foreign_invalid = true
            }
        }
        let (feature, build_issue) = build::inspect(root, dir, service, policy.builds);
        build_feature |= feature;
        let (accepted, route) = labels(service);
        bridges += usize::from(route) + service["ports"].as_array().map_or(0, Vec::len);
        bad_service |= !service.is_object();
        if !valid {
            bad_name = true;
            continue;
        }
        if !service.is_object() {
            services.push(Issue::Other);
            continue;
        }
        if service.get("build").is_some() {
            if build_issue || policy.emulated.contains(name) {
                services.push(if policy.builds && !policy.emulated.contains(name) {
                    Issue::BuildForm(name.clone())
                } else {
                    Issue::Other
                });
            }
        } else if !service["image"].is_string() {
            services.push(Issue::MissingImage(name.clone()))
        }
        if let Some(hosts) = service.get("extra_hosts")
            && !policy.dependencies
        {
            services.push(
                super::hosts::summary(hosts).map_or(Issue::Other, |aliases| Issue::ExtraHosts {
                    service: name.clone(),
                    aliases,
                }),
            );
        }
        if service.get("logging").is_some_and(|v| {
            !v.is_object()
                || v.get("driver")
                    .is_some_and(|d| !matches!(d.as_str(), Some("json-file" | "local" | "none")))
        }) {
            services.push(Issue::Logging(name.clone()))
        }
        if service.get("restart").is_some_and(|v| !v.is_string()) {
            services.push(Issue::Restart(name.clone()))
        }
        if !accepted {
            services.push(Issue::Other)
        }
        if service["healthcheck"]
            .get("x-hack-http")
            .is_some_and(|v| !super::probe(v))
        {
            services.push(Issue::HttpProbe(name.clone()))
        }
    }
    // Classification reads only the requested adaptation fields. Failure
    // to parse a needed field leaves the adaptation refusal as the single
    // finding, not an additional refusal for the unadapted backend.
    let bad_read = (policy.invalid_networks && external_network)
        || (policy.invalid_platforms && (!foreign.is_empty() || foreign_invalid));
    if bad_read {
        features.clear();
    } else {
        if build_feature {
            features.push(Issue::UnsupportedBuild);
        }
        if foreign.is_empty() && foreign_invalid {
            features.push(Issue::Other);
        }
        features.append(&mut foreign);
    }
    features.append(&mut services);
    for issue in [bad_name, bridges > 32, bad_service] {
        if issue {
            features.push(Issue::Other);
        }
    }
    features
}
