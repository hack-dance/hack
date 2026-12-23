//! Resolve each host once per status request. A published port is only a
//! useful alternative when it matches the serving route's upstream.
use super::{live::Runtime, view::Project};
use crate::{
    cli::Invocation,
    compose::{self, inventory::Container, ports},
    project,
    routes::{Backend, Lookups, Ready, Route},
};
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;
use std::{
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};
use url::Url;

#[derive(Serialize)]
pub(super) struct Engine {
    pub engine: &'static str,
    pub engine_source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine_reason: Option<&'static str>,
    pub provider: Option<&'static str>,
}

#[derive(Serialize)]
pub(super) struct Status {
    pub routes: Vec<Ready>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_freshness: Option<Value>,
}

struct Candidate<'a> {
    service: Option<&'a str>,
    serving: Option<bool>,
    direct: Option<String>,
}

type Candidates<'a> = IndexMap<String, Candidate<'a>>;
fn urls(label: &str) -> impl Iterator<Item = Url> {
    // Do not expand templates or treat the interior of an unresolved
    // expression as a hostname.
    let mut clean = label.to_owned();
    for (open, close) in [("{{", "}}"), ("${", "}")] {
        let mut rest = clean.as_str();
        let mut result = String::new();
        while let Some(start) = rest.find(open) {
            result.push_str(&rest[..start]);
            let Some(end) = rest[start..].find(close) else {
                rest = "";
                break;
            };
            result.push('*');
            rest = &rest[start + end + close.len()..];
        }
        result.push_str(rest);
        clean = result;
    }
    clean
        .split(|ch: char| ch.is_whitespace() || ch == ',')
        .filter(|site| !site.is_empty() && !site.contains(['*', '{', '}', '$']))
        .filter_map(|site| {
            if site.contains("://") {
                Url::parse(site).ok()
            } else {
                Url::parse(&format!("https://{site}")).ok()
            }
        })
        .filter(|url| {
            matches!(url.scheme(), "https" | "http")
                && url.username().is_empty()
                && url.password().is_none()
                && url.host().is_some()
        })
        .collect::<Vec<_>>()
        .into_iter()
}
fn address(url: &Url) -> &str {
    if url.path() == "/" && url.query().is_none() && url.fragment().is_none() {
        &url[..url::Position::BeforePath]
    } else {
        url.as_str()
    }
}

fn observed<'a>(out: &mut Candidates<'a>, runtime: &'a Runtime, serving: Option<bool>) {
    for (service, members) in &runtime.services {
        for m in members {
            let up = serving.map(|up| up && m.base["State"] == "running");
            let labels: Vec<_> = m
                .labels
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k.as_str(), v.as_str()?)))
                .collect();
            for &(key, label) in &labels {
                if !ports::site(key) {
                    continue;
                }
                for url in urls(label) {
                    let target = ports::upstream(&labels, url.host_str().unwrap_or_default());
                    let direct = if up == Some(true)
                        && (target.is_some()
                            || m.labels.get(format!("{key}.reverse_proxy")).is_none())
                    {
                        ports::direct(&url, m.base["Ports"].as_str().into_iter(), target.as_ref())
                    } else {
                        None
                    };
                    let address = address(&url);
                    if out.get(address).is_some_and(|old| {
                        old.serving == Some(true) && (direct.is_none() || old.direct.is_some())
                    }) {
                        continue;
                    }
                    out.insert(
                        address.into(),
                        Candidate {
                            service: Some(service),
                            serving: up,
                            direct,
                        },
                    );
                }
            }
        }
    }
}

fn candidates<'a>(p: &'a Project, branch: bool) -> Candidates<'a> {
    let runtime = p.live.runtime();
    let mut out = Candidates::new();
    let running = p.live.available.then(|| {
        p.live
            .cached_running
            .unwrap_or_else(|| p.checkout.present && runtime.is_some_and(|r| r.running() > 0))
    });
    if branch && let Some(runtime) = runtime {
        observed(&mut out, runtime, running);
        if !out.is_empty() {
            return out;
        }
    }
    let add = |out: &mut Candidates<'a>, service: Option<&'a str>, label: &str| {
        for url in urls(label) {
            let address = address(&url);
            if out.contains_key(address) {
                continue;
            }
            let members: Vec<&Container> = runtime
                .into_iter()
                .flat_map(|r| &r.services)
                .filter(|(name, _)| service.is_none_or(|s| s == *name))
                .flat_map(|(_, members)| members)
                .filter(|m| m.base["State"] == "running")
                .collect();
            let serving = running.map(|up| up && !members.is_empty());
            let direct = if !branch && serving == Some(true) {
                let labels: Vec<_> = service
                    .and_then(|s| p.checkout.labels.get(s))
                    .into_iter()
                    .flatten()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                let target = ports::upstream(&labels, url.host_str().unwrap_or_default());
                ports::direct(
                    &url,
                    members.iter().filter_map(|m| m.base["Ports"].as_str()),
                    target.as_ref(),
                )
            } else {
                None
            };
            out.insert(
                address.into(),
                Candidate {
                    service,
                    serving,
                    direct,
                },
            );
        }
    };
    for (service, hosts) in p.checkout.hosts.iter().flatten() {
        for host in hosts {
            add(&mut out, Some(service), host);
        }
    }
    if !branch {
        for (service, labels) in &p.checkout.labels {
            for (key, label) in labels {
                if ports::site(key) {
                    add(&mut out, Some(service), label);
                }
            }
        }
    }
    if out.is_empty()
        && let Some(host) = p.checkout.url.as_deref().or_else(|| {
            p.live
                .cached_running
                .is_none()
                .then(|| p.row["devHost"].as_str())
                .flatten()
        })
    {
        add(&mut out, None, host);
    }
    out
}

pub(super) fn inspect(
    projects: &mut [Project],
    branch: Option<&str>,
    cmd: &Invocation,
    signal: &AtomicUsize,
) -> Option<()> {
    let caddy = compose::caddy(signal);
    let cwd = project::Project::discover(Path::new("."), false).ok();
    let mut lookups = Lookups::default();
    for project in projects {
        if signal.load(Ordering::Relaxed) != 0 {
            break;
        }
        // A Direct observation already owns this row. A missing listener
        // is not permission to reconstruct the route from Compose labels.
        if project.live.observation.is_some() {
            continue;
        }
        if !cmd.flag("json") {
            project.live.caddy = caddy.as_deref().map(|ip| proxy(project, ip));
        }
        if cmd.path != "status" {
            continue;
        }
        let mut routes = Vec::new();
        for (url, c) in candidates(project, branch.is_some()) {
            if signal.load(Ordering::Relaxed) != 0 {
                return Some(());
            }
            routes.push(lookups.inspect(
                Route {
                    url: &url,
                    service: c.service,
                    serving: c.serving,
                    direct: c.direct,
                    backend: Backend::Compose(caddy.as_deref()),
                },
                signal,
            )?);
        }
        let checkout = project.row["repoRoot"]
            .as_str()
            .zip(project.row["projectDir"].as_str())
            .and_then(|(r, d)| project::Project::exact(Path::new(r), Path::new(d)));
        let env = |runtime: &Runtime, branch: Option<&str>| {
            let exact = checkout.as_ref()?;
            if runtime
                .dir()
                .is_some_and(|d| d != exact.dir && d != exact.root)
            {
                return None;
            }
            let running = runtime
                .services
                .iter()
                .filter(|(_, members)| members.iter().any(|m| m.base["State"] == "running"))
                .map(|(s, _)| s.as_str())
                .collect();
            compose::listing_env(
                exact,
                &runtime.project,
                branch,
                cwd.as_ref().map(|p| p.root.as_path()),
                running,
                cmd,
                signal,
            )
        };
        let env_freshness = project.live.runtime().and_then(|r| env(r, branch));
        for copy in &mut project.live.branches {
            copy.env_freshness = env(&copy.runtime, Some(&copy.branch));
        }
        project.live.status = Some(Status {
            routes,
            env_freshness,
        });
    }
    Some(())
}

// The proxy IP is independent of the address captured in each checkout's
// overrides. Show a restart hint only when both observations exist.
fn mapped(dir: &Path) -> Option<String> {
    let base = compose::internal_store(dir, None)?;
    let mut files = Vec::new();
    for entry in std::fs::read_dir(base.parent()?)
        .into_iter()
        .flatten()
        .flatten()
    {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "yml") && path != base {
            files.push(path);
        }
    }
    files.sort_by(|a, b| crate::output::locale_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    let mut limit = hack_config_compiler::MAX_INPUT_BYTES;
    std::iter::once(base)
        .chain(files)
        .chain([dir.join(".internal/compose.override.yml")])
        .find_map(|path| {
            let text = crate::inputs::document(&path)??;
            limit = limit.checked_sub(text.len())?;
            if !crate::inputs::ordinary_yaml(&text) {
                return None;
            }
            let yaml = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&text).ok()?;
            for svc in yaml.get("services")?.as_mapping()?.values() {
                let Some(hosts) = svc.get("extra_hosts") else {
                    continue;
                };
                let values = hosts
                    .as_mapping()
                    .into_iter()
                    .flat_map(|m| m.values())
                    .filter_map(|v| v.as_str())
                    .chain(
                        hosts
                            .as_sequence()
                            .into_iter()
                            .flatten()
                            .filter_map(|v| v.as_str()?.rsplit(['=', ':']).next()),
                    );
                if let Some(ip) = values
                    .map(str::trim)
                    .find(|v| v.parse::<std::net::Ipv4Addr>().is_ok())
                {
                    return Some(ip.to_owned());
                }
            }
            None
        })
}
fn proxy(project: &Project, ip: &str) -> String {
    match project.row["projectDir"]
        .as_str()
        .and_then(|s| mapped(Path::new(s)))
    {
        Some(addr) if addr == ip => format!("{ip} (hosts ok)"),
        Some(addr) => format!("{ip} (hosts {addr}, restart)"),
        None => format!("{ip} (hosts missing)"),
    }
}
