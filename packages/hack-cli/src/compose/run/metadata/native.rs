//! Use the same public host identity as the Compose projection. The direct
//! runtime reviews the augmented document, so never write an override file.
use super::{Branch, Identity, Routes, declared, labels, project_hosts};
use crate::project::Project;
use indexmap::{IndexMap, IndexSet};
use serde_yaml_ng::{Mapping, Value};
use std::collections::BTreeMap;

fn references_name(value: &Value) -> bool {
    match value {
        Value::String(s) => {
            let mut remaining = s.as_str();
            while let Some((_, tail)) = remaining.split_once('$') {
                if let Some(rest) = tail.strip_prefix('$') {
                    remaining = rest;
                    continue;
                }
                remaining = tail.strip_prefix('{').unwrap_or(tail);
                if let Some(rest) = remaining.strip_prefix("COMPOSE_PROJECT_NAME")
                    && !rest
                        .as_bytes()
                        .first()
                        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
                {
                    return true;
                }
            }
            false
        }
        Value::Mapping(map) => map.values().any(references_name),
        Value::Sequence(list) => list.iter().any(references_name),
        _ => false,
    }
}

fn sites(
    service: &mut Value,
    branch: Option<&Branch<'_>>,
    local: Option<(&str, &str)>,
) -> Option<(Vec<String>, bool)> {
    let all = labels(service, false)?;
    let upstream = all.iter().any(|(name, _)| *name == "caddy.reverse_proxy");
    let mut caddy = all.iter().filter(|(name, _)| *name == "caddy");
    let Some((_, sites)) = caddy.next() else {
        return Some((vec![], false));
    };
    if caddy.next().is_some() {
        return None;
    }
    let mut hosts = IndexSet::new();
    for part in sites.split(',') {
        let host = part.trim().trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() {
            continue;
        }
        if host.len() > 253
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        {
            return None;
        }
        hosts.insert(match branch {
            Some(b) => b.host(&host)?,
            None => host,
        });
    }
    // Append to the reviewed label, leaving the primary URL and OAuth
    // identity in declaration order. Never replace an explicit eighth name.
    let before = hosts.len();
    if upstream
        && hosts.len() < 8
        && let Some((key, dev)) = local
        && hosts
            .iter()
            .any(|h| h == dev || h.strip_suffix(dev).is_some_and(|p| p.ends_with('.')))
        && let Some(name) = hack_runtime_core::project::localhost::alias(key, dev)
    {
        hosts.insert(name);
    }
    if branch.is_some() || hosts.len() != before {
        let joined = if branch.is_some() {
            hosts
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        } else {
            // Retain invalid or duplicate input for the runtime to reject.
            format!("{sites}, {}", hosts.last()?)
        };
        let target = service.get_mut("labels")?;
        if let Some(map) = target.as_mapping_mut() {
            *map.get_mut("caddy")? = Value::String(joined);
        } else {
            let entry = target.as_sequence_mut()?.iter_mut().find(|v| {
                v.as_str()
                    .is_some_and(|s| s.split_once('=').is_some_and(|(k, _)| k.trim() == "caddy"))
            })?;
            *entry = Value::String(format!("caddy={joined}"));
        }
    }
    Some((hosts.into_iter().collect(), upstream))
}

pub(crate) struct NativeIdentity<'a> {
    pub project: &'a Project,
    pub settings: &'a serde_json::Value,
    pub name: &'a str,
    pub branch: Option<&'a str>,
    pub https: Option<u16>,
}

impl NativeIdentity<'_> {
    /// Project the declared hosts in Compose order without injecting
    /// service metadata or reading any managed environment values.
    pub fn status_sites(&self, doc: &mut Value) -> Option<Vec<crate::compose::NativeSite>> {
        use crate::compose::{NativeSite, ports};
        let hosts = project_hosts(self.project, self.settings)?;
        let branch = match self.branch {
            Some(slug) => Some(Branch::new(slug, &hosts)?),
            None => None,
        };
        let mut result = vec![];
        let dev = match &branch {
            Some(b) => b.host(&hosts.dev)?,
            None => hosts.dev.to_ascii_lowercase(),
        };
        for (key, service) in doc.get_mut("services")?.as_mapping_mut()? {
            let name = key.as_str()?;
            let (names, _) = sites(
                service,
                branch.as_ref(),
                self.https.map(|_| (name, dev.as_str())),
            )?;
            let labels = labels(service, false)?;
            for host in names {
                let url = match self.https {
                    None | Some(443) => format!("https://{host}"),
                    Some(port) => format!("https://{host}:{port}"),
                };
                result.push(NativeSite {
                    url,
                    service: Some(name.to_owned()),
                    dev: hosts.dev.clone(),
                    upstream: ports::upstream(&labels, &host),
                    notice: None,
                    local: None,
                });
            }
        }
        Some(result)
    }

    pub fn decorate(&self, doc: &mut Value) -> Option<BTreeMap<String, Vec<String>>> {
        let project_name = self
            .branch
            .map_or_else(|| self.name.to_owned(), |b| format!("{}--{b}", self.name));
        if references_name(doc.get("services")?) {
            if !project_name.as_bytes().first()?.is_ascii_alphanumeric()
                || !project_name.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_')
                })
            {
                return None;
            }
            doc.as_mapping_mut()?.insert(
                Value::String("name".into()),
                Value::String(project_name.clone()),
            );
        }
        let mut hosts = project_hosts(self.project, self.settings)?;
        let branch = match self.branch {
            Some(slug) => {
                let b = Branch::new(slug, &hosts)?;
                hosts.dev = b.host(&hosts.dev)?;
                if let Some(alias) = &mut hosts.alias {
                    *alias = b.host(alias)?;
                }
                Some(b)
            }
            None => None,
        };
        let url = |host: &str| match self.https {
            None | Some(443) => format!("https://{host}"),
            Some(port) => format!("https://{host}:{port}"),
        };
        let services = doc.get_mut("services")?.as_mapping_mut()?;
        let mut metadata = Identity {
            version: 1,
            branch: self.branch,
            compose_project: &project_name,
            hosts,
            services: IndexMap::new(),
        };
        let mut routes = BTreeMap::new();
        // Keep service order stable in the JSON value exposed to workloads.
        for (key, service) in services.iter_mut() {
            let key = key.as_str()?;
            let (mut names, upstream) = sites(
                service,
                branch.as_ref(),
                self.https.map(|_| (key, metadata.hosts.dev.as_str())),
            )?;
            if !names.is_empty() {
                metadata.services.insert(
                    key,
                    Routes {
                        urls: names.iter().map(|h| url(h)).collect(),
                    },
                );
                if upstream {
                    // The runtime compares canonical sets, not display order.
                    names.sort();
                    routes.insert(key.to_owned(), names);
                }
            }
        }
        let encoded = serde_json::to_string(&metadata).ok()?;
        let dev = metadata.hosts.dev;
        let alias = metadata.hosts.alias;
        let urls: IndexMap<String, IndexSet<String>> = metadata
            .services
            .into_iter()
            .map(|(s, r)| (s.into(), r.urls))
            .collect();
        for (key, service) in services {
            let key = key.as_str()?;
            let mut fields = vec![
                ("HACK_BRANCH", self.branch.unwrap_or("").to_owned()),
                ("HACK_DEV_HOST", dev.clone()),
                ("HACK_DEV_URL", url(&dev)),
                ("HACK_COMPOSE_PROJECT", project_name.clone()),
                ("HACK_RUNTIME_METADATA", encoded.clone()),
            ];
            if let Some(host) = &alias {
                fields.extend([
                    ("HACK_ALIAS_HOST", host.clone()),
                    ("HACK_ALIAS_URL", url(host)),
                ]);
            }
            fields.push(("HACK_SERVICE_NAME", key.into()));
            if let Some(routes) = urls.get(key) {
                fields.push(("HACK_SERVICE_URLS", serde_json::to_string(routes).ok()?));
                fields.push(("HACK_SERVICE_URL", routes.first()?.clone()));
            } else {
                fields.push(("HACK_SERVICE_URLS", "[]".into()));
            }
            let existing = declared(service)?;
            fields.retain(|(name, _)| !existing.contains(name));
            if fields.is_empty() {
                continue;
            }
            let map = service.as_mapping_mut()?;
            if map.get("environment").is_none_or(Value::is_null) {
                map.insert(
                    Value::String("environment".into()),
                    Value::Mapping(Mapping::new()),
                );
            }
            let env = map.get_mut("environment")?;
            for (name, value) in fields {
                let value = value.replace('$', "$$");
                if let Some(m) = env.as_mapping_mut() {
                    m.insert(Value::String(name.into()), Value::String(value));
                } else {
                    env.as_sequence_mut()?
                        .push(Value::String(format!("{name}={value}")));
                }
            }
        }
        Some(routes)
    }
}
