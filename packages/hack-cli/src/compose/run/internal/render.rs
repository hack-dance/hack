//! The DNS server applies only to services on hack-dev. Host mappings and
//! read-only trust mounts apply to every service, including dependencies.
use super::{Selection, Sources};
use crate::{compose::run::metadata, output};
use hack_config_compiler::MAX_INPUT_BYTES;
use serde_yaml_ng::Value;
use std::fmt::Write;

const CA: &str = "/etc/hack/ca/caddy-local-authority.crt";
const BUNDLE: &str = "/etc/hack/ca/trust-bundle.pem";

fn ingress(service: &Value) -> bool {
    let named = |s: &str| crate::settings::trim(s) == "hack-dev";
    let map = |value: &Value| {
        value
            .as_mapping()
            .is_some_and(|m| m.keys().any(|k| k.as_str().is_some_and(named)))
    };
    match service.get("networks") {
        Some(Value::Sequence(entries)) => entries
            .iter()
            .any(|v| v.as_str().is_some_and(named) || map(v)),
        Some(networks) => map(networks),
        None => false,
    }
}

fn hosts(selection: &Selection, sources: &Sources) -> Option<String> {
    let mut hosts = indexmap::IndexMap::new();
    if let Some(ip) = sources.addresses.as_ref().and_then(|a| a.caddy) {
        for name in metadata::internal_hosts(selection)? {
            hosts.insert(name, ip.to_string());
        }
    }
    // Replacing a Caddy entry keeps its slot. A managed tombstone has
    // already removed the alias, so the generated route remains visible.
    hosts.extend(sources.aliases.iter().cloned());
    let mut result = String::new();
    if hosts.is_empty() {
        return Some(result);
    }
    output::object_order(&mut hosts);
    result.push_str("    extra_hosts:\n");
    // Bun.YAML shares the single host map across services. It emits an
    // anchor only when at least two services refer to it.
    if selection.compose.services.len() > 1 {
        result.push_str("      &extra_hosts\n");
    }
    for (name, target) in hosts {
        let value = if target.starts_with("::") && target.parse::<std::net::Ipv6Addr>().is_ok() {
            serde_json::to_string(&target).ok()?
        } else {
            metadata::scalar(&target)?
        };
        writeln!(result, "      {}: {value}", metadata::scalar(&name)?).ok()?;
        if result.len() > MAX_INPUT_BYTES {
            return None;
        }
    }
    Some(result)
}

fn trust(sources: &Sources) -> Option<String> {
    let mut result = String::new();
    if let Some(cert) = &sources.cert {
        writeln!(
            result,
            "    volumes:\n      - {}:{CA}:ro",
            cert.path.to_str()?
        )
        .ok()?;
        if let Some(bundle) = &sources.bundle {
            writeln!(result, "      - {}:{BUNDLE}:ro", bundle.path.to_str()?).ok()?;
        }
        writeln!(
            result,
            "    environment:\n      NODE_EXTRA_CA_CERTS: {CA}\n      HACK_LOCAL_CA_CERT: {CA}"
        )
        .ok()?;
        // Replace-semantics variables must never point to a local CA alone.
        if sources.bundle.is_some() {
            for key in [
                "SSL_CERT_FILE",
                "CURL_CA_BUNDLE",
                "REQUESTS_CA_BUNDLE",
                "GIT_SSL_CAINFO",
                "HACK_HOST_TRUST_BUNDLE",
            ] {
                writeln!(result, "      {key}: {BUNDLE}").ok()?;
            }
        }
    }
    Some(result)
}

pub(super) fn document(selection: &Selection, sources: &Sources) -> Option<Option<String>> {
    let dns = sources.addresses.as_ref().and_then(|a| a.dns);
    let mapping = hosts(selection, sources)?;
    let trust = trust(sources)?;
    let empty = mapping.is_empty() && trust.is_empty();
    if dns.is_none() && empty {
        return Some(None);
    }
    // Service names were already checked by the runtime metadata renderer.
    let mut names = selection.compose.services.iter().collect::<Vec<_>>();
    names.sort_by(|a, b| output::locale_cmp(a, b));
    let mut doc = String::from("services:\n");
    for (index, name) in names.into_iter().enumerate() {
        let service = selection.yaml.get("services")?.get(name.as_str())?;
        let server = dns.filter(|_| ingress(service));
        if server.is_none() && empty {
            writeln!(doc, "  {name}: {{}}").ok()?;
        } else {
            writeln!(doc, "  {name}:").ok()?;
            if let Some(ip) = server {
                writeln!(doc, "    dns:\n      - {ip}").ok()?;
            }
            let hosts = if index == 0 || mapping.is_empty() {
                mapping.as_str()
            } else {
                "    extra_hosts:\n      *extra_hosts\n"
            };
            if doc
                .len()
                .checked_add(hosts.len())?
                .checked_add(trust.len())?
                > MAX_INPUT_BYTES
            {
                return None;
            }
            doc.push_str(hosts);
            doc.push_str(&trust);
        }
    }
    (doc.len() <= MAX_INPUT_BYTES).then_some(Some(doc))
}
