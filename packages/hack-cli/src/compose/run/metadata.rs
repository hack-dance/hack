//! Render the same public runtime identity as runtime-host-metadata.ts.
//! Restrict plain YAML scalars to unambiguous names. The two JSON fields
//! are JSON-quoted again for YAML. Declared service settings always win.
mod branch;
pub(crate) mod native;
use super::Selection;
use crate::{compose::freshness, project, settings};
use branch::Branch;
pub(super) use branch::scalar;
pub(crate) use branch::site_label;
use hack_config_compiler::MAX_INPUT_BYTES;
use indexmap::{IndexMap, IndexSet};
use serde::Serialize;
use serde_yaml_ng::Value;
use std::{collections::HashSet, fmt::Write};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Identity<'a> {
    version: u8,
    branch: Option<&'a str>,
    compose_project: &'a str,
    hosts: Hosts,
    services: IndexMap<&'a str, Routes>,
}

#[derive(Serialize)]
pub(in crate::compose) struct Hosts {
    dev: String,
    alias: Option<String>,
}

#[derive(Serialize)]
struct Routes {
    urls: IndexSet<String>,
}

fn plain(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        && !matches!(
            name.to_ascii_lowercase().as_str(),
            "true"
                | "false"
                | "null"
                | "yes"
                | "no"
                | "y"
                | "n"
                | "on"
                | "off"
                | "constructor"
                | "prototype"
                | "tostring"
        )
}

fn hosts(selection: &Selection) -> Option<Hosts> {
    let settings = &selection.compose.settings;
    if selection.instance.branch.is_some() && settings.get("dev_host").is_none() {
        return None;
    }
    project_hosts(&selection.project, settings)
}

/// The editor must qualify exactly the same family of hostnames as startup
/// and must omit hosts outside the branch namespace.
pub(crate) fn branch_routes<'a>(
    project: &project::Project,
    settings: &serde_json::Value,
    slug: &'a str,
) -> Option<impl Fn(&str) -> Option<String> + use<'a>> {
    let branch = Branch::new(slug, &project_hosts(project, settings)?)?;
    Some(move |host: &str| branch.host(host))
}

impl Hosts {
    pub(in crate::compose) fn rewrite(&self, host: &str, slug: Option<&str>) -> Option<String> {
        let Some(slug) = slug else {
            return Some(host.to_owned());
        };
        Some(
            Branch::new(slug, self)?
                .host(host)
                .unwrap_or_else(|| host.to_owned()),
        )
    }
    pub(in crate::compose) fn contains(&self, host: &str) -> bool {
        std::iter::once(self.dev.as_str())
            .chain(self.alias.as_deref())
            .any(|b| host == b || host.strip_suffix(b).is_some_and(|p| p.ends_with('.')))
    }
}

pub(in crate::compose) fn project_hosts(
    project: &project::Project,
    settings: &serde_json::Value,
) -> Option<Hosts> {
    let dev = match settings.get("dev_host") {
        Some(host) => host.as_str()?.to_owned(),
        None => {
            let base = project.root.file_name()?.to_str()?;
            if !base.is_ascii() {
                return None;
            }
            format!(
                "{}.hack",
                project::slug(base).unwrap_or_else(|| "project".into())
            )
        }
    };
    if !plain(&dev) {
        return None;
    }
    let alias = crate::compose::oauth::suffix(settings)
        .and_then(|tld| crate::compose::oauth::alias(&dev, &tld));
    Some(Hosts { dev, alias })
}

pub(in crate::compose) fn selected_host(
    project: &project::Project,
    settings: &serde_json::Value,
    slug: Option<&str>,
    prefer: &str,
) -> Option<Option<String>> {
    let hosts = project_hosts(project, settings)?;
    let selected = match (prefer, &hosts.alias) {
        ("dev", _) => &hosts.dev,
        (_, Some(alias)) => alias,
        ("alias", None) => return Some(None),
        (_, None) => &hosts.dev,
    };
    if !selected
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-_".contains(&b))
    {
        return None;
    }
    let host = match slug {
        Some(slug) => Branch::new(slug, &hosts)?.host(selected)?,
        None => selected.to_owned(),
    };
    Some(Some(host))
}

pub(in crate::compose) fn labels(service: &Value, branch: bool) -> Option<Vec<(&str, &str)>> {
    let Some(data) = service.get("labels") else {
        return Some(Vec::new());
    };
    if let Some(map) = data.as_mapping() {
        return map
            .iter()
            .map(|(key, value)| {
                let value = if branch {
                    match value.as_bool() {
                        Some(true) => "true",
                        Some(false) => "false",
                        None => value.as_str()?,
                    }
                } else {
                    value.as_str().unwrap_or_default()
                };
                Some((key.as_str()?, value))
            })
            .collect();
    }
    data.as_sequence()?
        .iter()
        .map(|s| {
            let line = s.as_str()?;
            let (key, value) = match line.split_once('=') {
                Some(pair) => pair,
                None if branch => return None,
                None => (line, ""),
            };
            Some((settings::trim(key), settings::trim(value)))
        })
        .collect()
}

fn urls(service: &Value, key: &str, branch: Option<&mut Branch<'_>>) -> Option<IndexSet<String>> {
    let labels = labels(service, branch.is_some())?;
    if labels.iter().any(|(name, _)| {
        settings::trim(name)
            .to_ascii_lowercase()
            .starts_with("hack.dependencies.")
            && !matches!(
                settings::trim(name),
                "hack.dependencies.bootstrap"
                    | "hack.dependencies.cache-volume"
                    | "hack.dependencies.cache-protocol"
                    | "hack.dependencies.cache-generation"
                    | "hack.dependencies.cache-verify"
                    | "hack.dependencies.lockfiles"
                    | "hack.dependencies.runtime-files"
            )
    }) {
        return None;
    }
    let rewritten = match branch {
        Some(branch) => branch.labels(key, &labels)?,
        None => None,
    };
    let label = rewritten.as_deref().or_else(|| {
        labels
            .iter()
            .find(|(name, _)| *name == "caddy")
            .map(|(_, v)| *v)
    });
    Some(
        site_hosts(label)?
            .into_iter()
            .map(|host| format!("https://{host}"))
            .collect(),
    )
}

/// Read the unnumbered label as runtime-host-metadata and the internal
/// host map do. Both omit templates, wildcard sites and explicit ports.
pub(crate) fn concrete_host(site: &str) -> Option<&str> {
    let site = site
        .strip_prefix("https://")
        .or_else(|| site.strip_prefix("http://"))
        .unwrap_or(site);
    let host = site.split('/').next()?;
    (!host.is_empty() && !host.contains(['*', '{', '}', '$', ':'])).then_some(host)
}
fn site_hosts(label: Option<&str>) -> Option<IndexSet<&str>> {
    let mut names = IndexSet::new();
    if let Some(value) = label {
        for site in value.split(',').map(settings::trim) {
            let Some(host) = concrete_host(site) else {
                continue;
            };
            // The URL is always prefixed with a scheme, so a numeric
            // first label (for example a branch number) is unambiguous.
            if !host
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
                || !host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            {
                return None;
            }
            names.insert(host);
        }
    }
    Some(names)
}

/// The internal override sorts the original hosts before applying the
/// branch. Runtime metadata uses the effective labels in declaration order.
pub(super) fn internal_hosts(selection: &Selection) -> Option<IndexSet<String>> {
    let mut names = IndexSet::new();
    for (_, service) in selection.yaml.get("services")?.as_mapping()? {
        let mut label = None;
        for (key, value) in labels(service, true)? {
            if key == "caddy" && label.replace(value).is_some() {
                return None;
            }
        }
        names.extend(site_hosts(label)?);
    }
    names.sort_by(|a, b| crate::output::locale_cmp(a, b));
    if let Some(slug) = &selection.instance.branch {
        let branch = Branch::new(slug, &hosts(selection)?)?;
        return Some(
            names
                .into_iter()
                .filter_map(|name| branch.host(name))
                .collect(),
        );
    }
    Some(names.into_iter().map(str::to_owned).collect())
}

fn declared(service: &Value) -> Option<HashSet<&str>> {
    let Some(env) = service.get("environment").filter(|v| !v.is_null()) else {
        return Some(HashSet::new());
    };
    if let Some(map) = env.as_mapping() {
        return map.keys().map(Value::as_str).collect();
    }
    env.as_sequence()?
        .iter()
        .map(|v| Some(settings::trim(v.as_str()?.split('=').next()?)))
        .collect()
}

pub(in crate::compose) struct Overrides {
    pub labels: Option<String>,
    pub runtime: String,
}

impl Overrides {
    /// Route labels precede runtime metadata. Both belong to this checkout
    /// and copy. The env overlay, if any, is common to the checkout.
    pub(super) fn prepare(self, selection: &Selection) -> Option<Vec<super::Generated>> {
        use super::Generated;
        let dir = &selection.project.dir;
        let mut files = Vec::new();
        if let Some(slug) = selection.instance.branch.as_deref() {
            if let Some(labels) = self.labels {
                files.push(Generated::prepare(
                    dir,
                    c".branch",
                    &format!("compose.{slug}.override.yml"),
                    labels,
                )?);
            }
            files.push(Generated::prepare(
                dir,
                c".branch",
                &format!("compose.{slug}.runtime.override.yml"),
                self.runtime,
            )?);
        } else {
            files.push(Generated::prepare(
                dir,
                c".internal",
                "compose.runtime.override.yml",
                self.runtime,
            )?);
        }
        Some(files)
    }
}

pub(in crate::compose) fn render(selection: &Selection, name: &str) -> Option<Overrides> {
    render_for(
        selection,
        name,
        selection.instance.branch.as_deref(),
        hosts(selection)?,
    )
}

pub(in crate::compose) fn main_runtime(selection: &Selection) -> Option<String> {
    let hosts = project_hosts(&selection.project, &selection.compose.settings)?;
    Some(render_for(selection, &selection.main_project()?, None, hosts)?.runtime)
}

fn render_for(
    selection: &Selection,
    name: &str,
    slug: Option<&str>,
    mut hosts: Hosts,
) -> Option<Overrides> {
    if !plain(name) || selection.yaml.get("include").is_some() {
        return None;
    }
    let services = selection.yaml.get("services")?.as_mapping()?;
    let mut branch = None;
    let branch_value = if let Some(slug) = slug {
        let routes = Branch::new(slug, &hosts)?;
        hosts.dev = routes.host(&hosts.dev)?;
        if let Some(alias) = &mut hosts.alias {
            *alias = routes.host(alias)?;
        }
        let value = routes.value()?;
        branch = Some(routes);
        value
    } else {
        String::from("\"\"")
    };
    let mut doc = Identity {
        version: 1,
        branch: slug,
        compose_project: name,
        hosts,
        services: IndexMap::new(),
    };
    for (key, service) in services {
        let key = key.as_str()?;
        if !freshness::service_name(key)
            || !plain(key)
            || !service.is_mapping()
            || service.get("extends").is_some()
        {
            return None;
        }
        let urls = urls(service, key, branch.as_mut())?;
        if !urls.is_empty() {
            doc.services.insert(key, Routes { urls });
        }
    }
    let metadata = serde_json::to_string(&serde_json::to_string(&doc).ok()?).ok()?;
    let mut text = String::from("services:\n");
    for (key, service) in services {
        let key = key.as_str()?;
        let declared = declared(service)?;
        let mut entry = String::new();
        let mut add = |field: &str, value: &str| -> Option<()> {
            if !declared.contains(field) {
                if entry.is_empty() {
                    writeln!(entry, "  {key}:\n    environment:").ok()?;
                }
                writeln!(entry, "      {field}: {value}").ok()?;
            }
            Some(())
        };
        add("HACK_BRANCH", &branch_value)?;
        add("HACK_DEV_HOST", &doc.hosts.dev)?;
        add("HACK_DEV_URL", &format!("https://{}", doc.hosts.dev))?;
        add("HACK_COMPOSE_PROJECT", name)?;
        add("HACK_RUNTIME_METADATA", &metadata)?;
        if let Some(alias) = &doc.hosts.alias {
            add("HACK_ALIAS_HOST", alias)?;
            add("HACK_ALIAS_URL", &format!("https://{alias}"))?;
        }
        add("HACK_SERVICE_NAME", key)?;
        if let Some(routes) = doc.services.get(key) {
            let urls = serde_json::to_string(&routes.urls).ok()?;
            add("HACK_SERVICE_URLS", &serde_json::to_string(&urls).ok()?)?;
            add("HACK_SERVICE_URL", routes.urls.first()?)?;
        } else {
            add("HACK_SERVICE_URLS", "\"[]\"")?;
        }
        if text.len() + entry.len() > MAX_INPUT_BYTES {
            return None;
        }
        text.push_str(&entry);
    }
    (text != "services:\n").then(|| Overrides {
        labels: branch.and_then(Branch::finish),
        runtime: text,
    })
}

mod authored;
pub(in crate::compose) use authored::runtime as authored;
