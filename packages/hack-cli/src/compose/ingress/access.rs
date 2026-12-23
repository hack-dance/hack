//! After a failed run, a fresh lookup can find the proxy missing. In that
//! case prefer a published port of a running service in this checkout.
//! An inconclusive inventory supplies no hint or permission to replay.
use super::{PROTOCOL, capture, prepare};
use crate::{compose::target::Selection, settings};
use indexmap::{IndexMap, IndexSet};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr},
    sync::atomic::AtomicUsize,
};

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn published(raw: &str) -> Option<String> {
    let (endpoint, target) = raw.split_once("->")?;
    let (host, port) = endpoint.rsplit_once(':')?;
    if !digits(target) || !digits(port) {
        return None;
    }
    let host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    let ip = host.parse::<IpAddr>().ok()?;
    let addr = match host {
        "0.0.0.0" => "127.0.0.1",
        "::" => "::1",
        _ => host,
    };
    Some(match ip {
        IpAddr::V4(_) => format!("{addr}:{port}"),
        IpAddr::V6(_) => format!("[{addr}]:{port}"),
    })
}

#[derive(Deserialize)]
struct Networks {
    #[serde(rename = "Networks")]
    entries: IndexMap<String, Value>,
}

#[derive(Deserialize)]
struct Detail {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Config")]
    config: Option<Value>,
    #[serde(rename = "NetworkSettings")]
    networks: Option<Networks>,
}

impl Detail {
    fn ip(&self) -> Option<Ipv4Addr> {
        self.networks
            .as_ref()?
            .entries
            .values()
            .find_map(|entry| entry["IPAddress"].as_str()?.parse().ok())
    }
}

fn inspect(ids: Vec<String>, signal: &AtomicUsize) -> Option<Vec<Detail>> {
    if ids.is_empty() {
        return Some(Vec::new());
    }
    let mut args = vec![
        "inspect".into(),
        "--format".into(),
        PROTOCOL.runtime_inspect.clone(),
    ];
    args.extend(ids);
    let out = capture(prepare(&args)?, signal).ok()?;
    let text = std::str::from_utf8(&out.stdout).ok()?;
    if let Ok(rows) = serde_json::from_str::<Vec<Detail>>(text) {
        return Some(rows);
    }
    Some(
        text.lines()
            .filter_map(|s| serde_json::from_str(s).ok())
            .collect(),
    )
}

fn labels(detail: Option<&Detail>, row: &Value) -> Value {
    if let Some(info) = detail {
        return info
            .config
            .as_ref()
            .map(|config| config["Labels"].clone())
            .unwrap_or_default();
    }
    let mut labels = serde_json::Map::new();
    for entry in row["Labels"].as_str().unwrap_or_default().split(',') {
        if let Some((key, value)) = entry.split_once('=') {
            labels.insert(
                settings::trim(key).to_owned(),
                Value::String(settings::trim(value).to_owned()),
            );
        }
    }
    Value::Object(labels)
}

fn id(row: &Value) -> Option<&str> {
    row["ID"]
        .as_str()
        .or_else(|| row["Id"].as_str())
        .filter(|s| !s.is_empty())
}

/// A read-only Compose observation for route discovery. Never use display
/// labels as mutation authority. Exact-ID operations have their own checks.
pub(in crate::compose) struct Container {
    pub project: String,
    pub service: String,
    pub directory: String,
    pub ports: String,
    pub running: bool,
    ip: Option<Ipv4Addr>,
}

pub(in crate::compose) fn inventory(signal: &AtomicUsize) -> Option<Vec<Container>> {
    containers(signal, false)
}

pub(in crate::compose) fn grafana(signal: &AtomicUsize) -> Option<Vec<Container>> {
    let mut result = containers(signal, true)?;
    result.retain(|entry| entry.service == "grafana");
    Some(result)
}

fn containers(signal: &AtomicUsize, include_global: bool) -> Option<Vec<Container>> {
    let args = [
        "ps",
        "-a",
        "--no-trunc",
        "--filter",
        "label=com.docker.compose.project",
        "--format",
        "json",
    ]
    .map(String::from);
    let out = capture(prepare(&args)?, signal).ok()?;
    if !out.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&out.stdout).ok()?;
    let rows = text
        .lines()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .collect::<Vec<_>>();
    let ids = rows
        .iter()
        .filter_map(id)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if ids.len() > 4096
        || ids
            .iter()
            .any(|s| !s.bytes().all(|c| c.is_ascii_alphanumeric()))
    {
        return None;
    }
    let details = inspect(ids, signal)?;
    let mut index = HashMap::new();
    for item in &details {
        index.insert(item.id.as_str(), item);
        if let Some(short) = item.id.get(..12) {
            index.insert(short, item);
        }
    }
    let home = settings::home()?;
    let home = home.to_str()?;
    let mut result = Vec::new();
    for row in rows {
        let detail = id(&row).and_then(|key| index.get(key).copied());
        let labels = labels(detail, &row);
        let (Some(service), Some(project)) = (
            labels["com.docker.compose.service"].as_str(),
            labels["com.docker.compose.project"].as_str(),
        ) else {
            continue;
        };
        let dir = labels["com.docker.compose.project.working_dir"]
            .as_str()
            .unwrap_or_default();
        if project.is_empty()
            || (!include_global && dir.starts_with(home))
            || service.is_empty()
            || service.chars().any(char::is_control)
            || labels["com.docker.compose.oneoff"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("true"))
        {
            continue;
        }
        result.push(Container {
            project: project.into(),
            service: service.into(),
            directory: dir.into(),
            ports: row["Ports"].as_str().unwrap_or_default().into(),
            running: row["State"] == "running",
            ip: detail.and_then(Detail::ip),
        });
    }
    Some(result)
}

pub(in crate::compose) fn direct(selection: &Selection, signal: &AtomicUsize) -> Option<String> {
    let checkout = selection.project.dir.to_str()?;
    let mut project = selection.compose.name.clone();
    if let Some(slug) = &selection.instance.branch {
        project.push_str("--");
        project.push_str(slug);
    }
    let mut services = IndexMap::<String, Vec<_>>::new();
    let items = inventory(signal)?;
    for item in &items {
        if item.project != project {
            continue;
        }
        let group = services.entry(item.service.clone()).or_default();
        if item.running && item.directory == checkout {
            group.push((item.ports.as_str(), item.ip));
        }
    }
    let mut fallback = None;
    for (service, containers) in services {
        for (ports, ip) in containers {
            let tcp = || {
                ports
                    .split(',')
                    .filter_map(|s| s.trim_start_matches(settings::space).strip_suffix("/tcp"))
            };
            let endpoints = tcp().filter_map(published).collect::<IndexSet<_>>();
            if !endpoints.is_empty() {
                return Some(format!(
                    "Reach {service} directly at {}.",
                    endpoints.into_iter().collect::<Vec<_>>().join(", ")
                ));
            }
            if cfg!(target_os = "linux")
                && let Some(ip) = ip
                && fallback.is_none()
            {
                let mut list = tcp()
                    .filter(|p| digits(p))
                    .map(|p| format!("{ip}:{p}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                if list.is_empty() {
                    list = format!("{ip} on its listening port");
                }
                fallback = Some(format!(
                    "Container address for {service}: {list} (if reachable from this host)."
                ));
            }
        }
    }
    fallback
}
