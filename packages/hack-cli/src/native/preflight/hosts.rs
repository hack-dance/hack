//! File-only check for project aliases. Service-specific declarations
//! can repeat an alias only when their compiled targets agree with the
//! project. Runtime review still checks the actual dependency bindings.
use super::Policy;
use crate::compose;
use hack_runtime_core::project::{inputs::preview_compose_text, split_extra_host};
use serde_json::Value;
use std::{collections::BTreeSet, path::Path};

const MAX_ALIASES: usize = 32;

fn dns_name(host: &str) -> bool {
    host.len() <= 253
        && host.bytes().any(|b| b != b'.' && !b.is_ascii_digit())
        && host.split('.').all(|part| {
            (1..=63).contains(&part.len())
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}
fn valid_alias(host: &str, target: &str) -> bool {
    target == "host-gateway"
        && host != "localhost"
        && !host.ends_with(".localhost")
        && host != "localhost.localdomain"
        && dns_name(host)
}

/// Alias names are project inputs. Diagnostics disclose only counts and
/// the well-known Docker hostname. A duplicate uses the generic guidance.
pub(super) fn summary(entries: &Value) -> Option<super::HostAliases> {
    let mut aliases = super::HostAliases::default();
    let mut seen = BTreeSet::new();
    let ok = visit(entries, |name, target| {
        let Some(name) = preview_compose_text(name) else {
            return Some(true);
        };
        let compiled = name.strip_suffix('.').unwrap_or(&name).to_ascii_lowercase();
        if !dns_name(&compiled) {
            return Some(true);
        }
        if !seen.insert(compiled.clone()) {
            return Some(false);
        }
        if preview_compose_text(target).as_deref() == Some("host-gateway") {
            if compiled == "host.docker.internal" {
                aliases.docker = true;
            } else if compiled.ends_with(".hack") || compiled.ends_with(".hack.local") {
                aliases.routes += 1;
            } else {
                aliases.others += 1;
            }
        }
        Some(true)
    })?;
    Some(if ok {
        aliases
    } else {
        super::HostAliases::default()
    })
}

fn visit(entries: &Value, mut add: impl FnMut(&str, &str) -> Option<bool>) -> Option<bool> {
    match entries {
        Value::Object(items) => {
            for (name, value) in items {
                let Some(target) = value.as_str() else {
                    return Some(false);
                };
                if !add(name, target)? {
                    return Some(false);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                let Some(text) = item.as_str() else {
                    return Some(false);
                };
                let Some((name, target)) = split_extra_host(text) else {
                    return Some(false);
                };
                if !add(name, target)? {
                    return Some(false);
                }
            }
        }
        _ => return Some(false),
    }
    Some(true)
}

fn compatible(service: &Value, aliases: &BTreeSet<&str>) -> Option<bool> {
    if !service.is_object() {
        return Some(false);
    }
    let Some(entries) = service.get("extra_hosts") else {
        return Some(true);
    };
    let mut seen = BTreeSet::new();
    let mut total = aliases.len();
    let add = |name: &str, target: &str| -> Option<bool> {
        // Dynamic keys and values require the actual interpolation context.
        if name.contains('$') || target.contains('$') {
            return None;
        }
        let compiled = name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase();
        if dns_name(&compiled) {
            if aliases.contains(compiled.as_str()) {
                if target != "host-gateway" {
                    return Some(false);
                }
            } else {
                total += 1
            }
            if !seen.insert(compiled) {
                return Some(false);
            }
        } else {
            total += 1
        }
        Some(true)
    };
    if !visit(entries, add)? {
        return Some(false);
    }
    // If all aliases were already declared there is no insertion to
    // check. Leave the service's own size limit to service review.
    Some(total <= MAX_ALIASES || aliases.iter().all(|k| seen.contains(*k)))
}

pub(super) fn count(
    cfg: &Value,
    dir: &Path,
    primary: Option<&Path>,
    services: &Value,
    policy: &Policy,
) -> Option<usize> {
    let Some(hosts) = compose::project_aliases(dir, primary, cfg) else {
        return Some(1);
    };
    if hosts.is_empty() {
        return Some(0);
    }
    if !policy.dependencies
        || hosts.len() > MAX_ALIASES
        || !hosts.iter().all(|(name, value)| valid_alias(name, value))
    {
        return Some(1);
    }
    let aliases = hosts
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<BTreeSet<_>>();
    for service in services.as_object()?.values() {
        if !compatible(service, &aliases)? {
            return Some(1);
        }
    }
    Some(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn declarations_use_the_compiled_dns_name_and_require_one_matching_gateway() {
        let names = BTreeSet::from(["api.test"]);
        for (entries, expected) in [
            (json!({"API.test.":"host-gateway"}), Some(true)),
            (json!(["API.test.=127.0.0.1"]), Some(false)),
            (
                json!(["API.test=host-gateway", "api.test.:host-gateway"]),
                Some(false),
            ),
            (json!(["api.test:$TARGET"]), None),
            (json!({"api.test":true}), Some(false)),
        ] {
            assert_eq!(
                compatible(&json!({"extra_hosts":entries}), &names),
                expected
            );
        }
        for invalid in [
            "localhost",
            "test.localhost",
            "localhost.localdomain",
            "UPPER",
            "abc-",
            "127.1",
            "...",
            "bad..name",
        ] {
            assert!(!valid_alias(invalid, "host-gateway"));
        }
    }
}
