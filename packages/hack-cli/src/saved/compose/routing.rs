//! The saved document is authoritative for opening an authored Compose site.
//! Check the proof, resolved sites, workload labels and physical networks
//! together. Never infer an origin from a label supplied by a container.
pub(crate) mod claims;
mod resolution;
use super::{generation::valid, hexadecimal, network};
pub(crate) use resolution::{OpenError, Resolution};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

pub(crate) const INGRESS: &str = "hack-dev";

fn label(s: &str) -> bool {
    (1..=63).contains(&s.len())
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
fn hostname(s: &str) -> bool {
    s.len() <= 253 && s.split('.').all(label)
}
fn names(items: &[String]) -> bool {
    items.windows(2).all(|w| w[0] < w[1]) && items.iter().all(|s| s.contains('.') && hostname(s))
}

fn binding(value: &Value) -> bool {
    value.as_object().is_some_and(|m| m.len() == 4)
        && hexadecimal(&value["networkId"], 64)
        && hexadecimal(&value["proxyId"], 64)
        && value["engineId"].as_str().is_some_and(|s| {
            (1..=128).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b":-".contains(&b))
        })
        && value["proxyIp"].as_str().is_some_and(|s| {
            s.split('.').count() == 4
                && s.split('.').all(|part| {
                    part.len() <= 3
                        && part.bytes().all(|b| b.is_ascii_digit())
                        && part.parse::<u8>().is_ok()
                })
        })
}

#[derive(serde::Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Site {
    pub service: String,
    pub protocol: String,
    pub port: u16,
    pub origins: Vec<String>,
    pub hostnames: Vec<String>,
}

impl Site {
    pub(crate) fn valid(&self) -> Option<()> {
        if !valid(&self.service)
            || !matches!(self.protocol.as_str(), "http" | "https")
            || self.port == 0
            || self.hostnames.is_empty()
            || !names(&self.hostnames)
            || !self.origins.windows(2).all(|w| w[0] < w[1])
        {
            return None;
        }
        let mut hosts = BTreeSet::new();
        for origin in &self.origins {
            let url = Url::parse(origin).ok()?;
            if !matches!(url.scheme(), "http" | "https")
                || url.port().is_some()
                || url.origin().ascii_serialization() != *origin
            {
                return None;
            }
            hosts.insert(url.host_str()?.to_owned());
        }
        hosts.iter().eq(&self.hostnames).then_some(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u8,
    reference: claims::Reference,
    binding: Value,
    hostnames: Vec<String>,
    routes: Vec<Site>,
    resolution: Value,
}

#[derive(PartialEq)]
pub(crate) struct Ingress {
    pub binding: claims::Binding,
    pub proxy_ip: String,
    pub reference: claims::Reference,
    pub names: Vec<String>,
    pub sites: Vec<Site>,
    pub addresses: BTreeMap<String, Vec<String>>,
}
impl Ingress {
    pub(crate) fn endpoint(&self, service: &str, name: &str) -> Option<&str> {
        (name == INGRESS && self.addresses.contains_key(service))
            .then_some(self.binding.network_id.as_str())
    }
}

pub(super) fn read(
    mut doc: Value,
    identity: &Value,
    generation: &str,
) -> Option<Option<Resolution>> {
    extract(&mut doc, identity, generation).map(|(resolution, _)| resolution)
}

/// Authenticate the public route metadata and labels together. The remaining
/// document contains only the owned networks. The external ingress must
/// never be included in a project inventory or treated as removable.
pub(super) fn extract(
    doc: &mut Value,
    identity: &Value,
    generation: &str,
) -> Option<(Option<Resolution>, Option<Ingress>)> {
    let Some(value) = doc.as_object_mut()?.remove("x-hack-native-routing") else {
        sites(doc, &[], identity, generation)?;
        return Some((None, None));
    };
    let saved: Saved = serde_json::from_value(value).ok()?;
    if saved.version != 1
        || !binding(&saved.binding)
        || !saved.reference.identifies(generation)
        || !names(&saved.hostnames)
    {
        return None;
    }
    let mut used = BTreeSet::new();
    for site in &saved.routes {
        site.valid()?;
        for name in &site.hostnames {
            if !used.insert(name) || saved.hostnames.binary_search(name).is_err() {
                return None;
            }
        }
    }
    sites(doc, &saved.routes, identity, generation)?;
    let resolution = if saved.resolution.is_null() {
        saved.routes.is_empty().then_some(None)?
    } else {
        Some(Resolution::parse(saved.resolution, &saved.routes)?)
    };
    let mut addresses = BTreeMap::<String, Vec<String>>::new();
    for site in &saved.routes {
        addresses
            .entry(site.service.clone())
            .or_default()
            .extend(site.origins.iter().cloned());
    }
    Some((
        resolution,
        Some(Ingress {
            binding: claims::Binding {
                engine_id: saved.binding["engineId"].as_str()?.to_owned(),
                network_id: saved.binding["networkId"].as_str()?.to_owned(),
                proxy_id: saved.binding["proxyId"].as_str()?.to_owned(),
            },
            proxy_ip: saved.binding["proxyIp"].as_str()?.to_owned(),
            reference: saved.reference,
            names: saved.hostnames,
            sites: saved.routes,
            addresses,
        }),
    ))
}

/// Render from the current compiler result. Never use a saved origin to
/// decide what the current project would have advertised.
pub(crate) fn planned(
    routing: &hack_config_compiler::routing::RoutingResolution,
) -> Option<Vec<Site>> {
    use hack_config_compiler::routing::HttpProtocol;
    let mut seen = BTreeSet::new();
    let mut planned = Vec::new();
    for route in routing.routes.values() {
        let mut origins = vec![route.origin.clone()];
        origins.extend(route.aliases.values().cloned());
        origins.sort();
        let mut hosts = BTreeSet::new();
        for origin in &origins {
            if !seen.insert(origin.to_owned()) {
                return None;
            }
            hosts.insert(Url::parse(origin).ok()?.host_str()?.to_owned());
        }
        let site = Site {
            service: route.service.clone(),
            protocol: match route.protocol {
                HttpProtocol::Http => "http",
                HttpProtocol::Https => "https",
            }
            .into(),
            port: route.port,
            origins,
            hostnames: hosts.into_iter().collect(),
        };
        site.valid()?;
        planned.push(site);
    }
    (!planned.is_empty()).then_some(planned)
}

pub(crate) fn attach(work: &mut Value, sites: &[&Site]) -> Option<()> {
    if work["labels"]["io.hack.native-config.workload"] != "service" {
        return None;
    }
    let labels = work.get_mut("labels")?.as_object_mut()?;
    for (key, value) in route_labels(sites) {
        if labels.insert(key, Value::String(value)).is_some() {
            return None;
        }
    }
    match work.get_mut("networks") {
        Some(Value::Object(attachments)) => {
            if attachments.insert("ingress".into(), json!({})).is_some() {
                return None;
            }
        }
        None => work["networks"] = json!(["default", "ingress"]),
        _ => return None,
    }
    Some(())
}

fn managed_label(key: &str) -> bool {
    matches!(key, "caddy" | "caddy_ingress_network")
        || key
            .strip_prefix("caddy_")
            .and_then(|s| s.split('.').next())
            .is_some_and(|prefix| !prefix.is_empty() && prefix.bytes().all(|b| b.is_ascii_digit()))
}

fn route_labels(sites: &[&Site]) -> BTreeMap<String, String> {
    let mut expected = BTreeMap::new();
    if !sites.is_empty() {
        expected.insert("caddy_ingress_network".to_owned(), INGRESS.to_owned());
    }
    for (i, site) in sites.iter().enumerate() {
        let prefix = format!("caddy_{i}");
        expected.insert(prefix.clone(), site.origins.join(", "));
        expected.insert(
            format!("{prefix}.reverse_proxy"),
            format!("{{{{upstreams {} {}}}}}", site.protocol, site.port),
        );
        if site.origins.iter().any(|s| s.starts_with("https://")) {
            expected.insert(format!("{prefix}.tls"), "internal".to_owned());
        }
    }

    expected
}

fn labels(work: &Value, sites: &[&Site]) -> Option<()> {
    let actual = work["labels"].as_object()?;
    let expected = route_labels(sites);
    (actual.keys().filter(|key| managed_label(key)).count() == expected.len()
        && expected
            .iter()
            .all(|(k, v)| actual.get(k).and_then(Value::as_str) == Some(v)))
    .then_some(())
}

// Authenticate the external edge, then check all private bridges and
// per-network aliases with the ordinary workload reader. This in-memory
// projection is never persisted or used to issue a Compose command.
fn detach_ingress(work: &mut Value) -> Option<()> {
    if work["labels"]["io.hack.native-config.workload"] != "service" {
        return None;
    }
    match work.get_mut("networks")? {
        Value::Array(list) if list.len() == 2 => {
            let i = list.iter().position(|s| s == "ingress")?;
            list.remove(i);
        }
        Value::Object(map) if map.len() >= 2 => {
            let ingress = map.remove("ingress")?;
            if ingress != json!({}) && ingress != json!({"aliases":[]}) {
                return None;
            }
        }
        _ => return None,
    }
    Some(())
}

fn sites(doc: &mut Value, selected: &[Site], identity: &Value, generation: &str) -> Option<()> {
    let mut grouped: BTreeMap<&str, Vec<&Site>> = BTreeMap::new();
    for site in selected {
        grouped.entry(&site.service).or_default().push(site);
    }
    for (key, work) in doc["services"].as_object_mut()? {
        let routes = grouped.remove(key.as_str()).unwrap_or_default();
        labels(work, &routes)?;
        if !routes.is_empty() {
            detach_ingress(work)?;
            work["labels"]
                .as_object_mut()?
                .retain(|key, _| !managed_label(key));
        }
    }
    if !grouped.is_empty() {
        return None;
    }
    if !selected.is_empty() {
        let network = doc["networks"].as_object_mut()?.remove("ingress")?;
        if network != json!({"external":true,"name":INGRESS}) {
            return None;
        }
        network::read(
            doc,
            identity["composeProject"].as_str()?,
            identity["ownerToken"].as_str()?,
            generation,
        )?;
    }
    Some(())
}

#[cfg(test)]
mod tests;
