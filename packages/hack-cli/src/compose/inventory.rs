//! One bounded Docker observation for inventory, status and pruning.
//! Only inspect container IDs from the listing. Group services in Docker
//! order, then sort projects using the same comparison as projects.
mod lifecycle;
pub(crate) use lifecycle::processes;

use super::{client::PROTOCOL, resource, resources::Engine};
use crate::{output, settings};
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::path::PathBuf;

const LIST: &[&str] = &[
    "ps",
    "-a",
    "--no-trunc",
    "--filter",
    "label=com.docker.compose.project",
    "--format",
    "json",
];

/// Copy status trusts only the checkout and project labels on each row.
/// An inspect pass would race the snapshot (and scale with container count).
pub(crate) fn copies(
    signal: &std::sync::atomic::AtomicUsize,
) -> Result<Vec<CopyMember>, &'static str> {
    let engine = Engine::new(signal).ok_or("E_DOCKER_UNAVAILABLE")?;
    copies_on(&engine.client())
}

pub(super) fn copies_on(
    client: &super::client::Client<'_>,
) -> Result<Vec<CopyMember>, &'static str> {
    use crate::{host::Program, process::Task};
    const MISSING: &str = "E_DOCKER_UNAVAILABLE";
    let signal = client.signal;
    let mut command = client.transport().ok_or(MISSING)?;
    command.args(LIST);
    let mut program = Program::isolated(&command).ok_or(MISSING)?;
    let reply = Task::capture_bounded(
        &mut program,
        &[],
        signal,
        std::time::Duration::from_secs(15),
        8 * 1024 * 1024,
        1024,
    )
    .map_err(|e| {
        if e.kind() == std::io::ErrorKind::TimedOut {
            "E_TIMEOUT"
        } else {
            MISSING
        }
    })?;
    if !reply.status.success() {
        return Err(if reply.status.code() == Some(124) {
            "E_TIMEOUT"
        } else {
            MISSING
        });
    }
    let home = settings::home();
    Ok(std::str::from_utf8(&reply.stdout)
        .map_err(|_| MISSING)?
        .lines()
        .filter_map(|line| {
            let row: Value = serde_json::from_str(line).ok()?;
            let labels = label_map(&row, None);
            let field = |k: &str| labels[k].as_str().filter(|s| !s.is_empty());
            let dir = PathBuf::from(super::ownership::label(
                &row["Labels"],
                resource::WORKING_DIR,
            )?);
            if !dir.is_absolute()
                || home.as_ref().is_some_and(|h| dir.starts_with(h))
                || field(ONEOFF).is_some_and(|s| s.eq_ignore_ascii_case("true"))
            {
                return None;
            }
            Some(CopyMember {
                dir,
                project: field(resource::PROJECT)?.to_owned(),
                service: field(resource::SERVICE)?.to_owned(),
                state: row["State"].as_str().unwrap_or_default().to_owned(),
                status: row["Status"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .collect())
}

pub(crate) struct CopyMember {
    pub dir: PathBuf,
    pub project: String,
    pub service: String,
    pub state: String,
    pub status: String,
}

const ONEOFF: &str = "com.docker.compose.oneoff";

fn label_map(row: &Value, detail: Option<&Value>) -> Value {
    if let Some(d) = detail {
        return Value::Object(
            d["Config"]["Labels"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(_, v)| v.is_string())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        );
    }
    let mut map = serde_json::Map::new();
    for part in row["Labels"].as_str().unwrap_or_default().split(',') {
        if let Some((key, value)) = part.split_once('=')
            && !key.trim().is_empty()
        {
            map.insert(key.trim().into(), json!(value.trim()));
        }
    }
    Value::Object(map)
}

fn inspect(engine: &Engine<'_>, ids: &[&str], sampling: bool) -> IndexMap<String, Value> {
    let mut entries = IndexMap::new();
    for chunk in ids.chunks(100) {
        let mut args = vec!["inspect", "--format", &PROTOCOL.runtime_inspect];
        args.extend_from_slice(chunk);
        let Some(raw) = engine.read(&args) else {
            continue;
        };
        let list = match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Array(items)) => items,
            Ok(single) => vec![single],
            Err(_) => raw
                .lines()
                .filter_map(|s| serde_json::from_str(s).ok())
                .collect(),
        };
        for item in list {
            if let Some(id) = item["Id"].as_str()
                && (resource::container_id(id) || (sampling && chunk.contains(&id)))
            {
                if let Some(short) = id.get(..12) {
                    entries.insert(short.into(), item.clone());
                }
                entries.insert(id.into(), item);
            }
        }
    }
    entries
}

pub(crate) struct Container {
    pub id: String,
    pub dir: Option<PathBuf>,
    pub labels: Value,
    pub base: Value,
    pub detail: Value,
}
pub(crate) type Projects = IndexMap<String, Services>;
pub(super) fn projects(engine: &Engine<'_>, global: bool) -> Result<Projects, String> {
    scan(engine, global, &output::Timings::new(false), false)
}
// Read-only stats may report exact short IDs. Keep destructive consumers
// on the full-ID inspect contract.
pub(super) fn samples(engine: &Engine<'_>, global: bool) -> Result<Projects, String> {
    scan(engine, global, &output::Timings::new(false), true)
}
fn scan(
    engine: &Engine<'_>,
    global: bool,
    timings: &output::Timings,
    sampling: bool,
) -> Result<Projects, String> {
    let raw = timings.measure("docker_list_ms", || engine.query(LIST))?;
    let records = raw
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect::<Vec<_>>();
    let id = |row: &Value| {
        row["ID"]
            .as_str()
            .or_else(|| row["Id"].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let ids = records
        .iter()
        .map(id)
        .filter(|s| {
            sampling && resource::name(s)
                || matches!(s.len(), 12 | 64) && s.bytes().all(|c| c.is_ascii_hexdigit())
        })
        .collect::<Vec<_>>();
    timings.inspected.set((ids.len(), ids.len().div_ceil(100)));
    let mut details = timings.measure("docker_inspect_ms", || {
        inspect(
            engine,
            &ids.iter().map(String::as_str).collect::<Vec<_>>(),
            sampling,
        )
    });
    let mut projects = Projects::new();
    let home = settings::home();
    for base in records {
        let id = id(&base);
        let detail = details.swap_remove(&id);
        let labels = label_map(&base, detail.as_ref());
        if labels[ONEOFF]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("true"))
        {
            continue;
        }
        let Some(project) = labels[resource::PROJECT].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(service) = labels[resource::SERVICE].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let dir = labels[resource::WORKING_DIR]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        if !global
            && dir
                .as_ref()
                .zip(home.as_ref())
                .is_some_and(|(d, p)| d.starts_with(p))
        {
            continue;
        }
        projects
            .entry(project.into())
            .or_default()
            .entry(service.into())
            .or_default()
            .push(Container {
                id,
                base,
                dir,
                labels,
                detail: detail.unwrap_or_default(),
            });
    }
    projects.sort_by(|a, _, b, _| output::locale_cmp(a, b));
    Ok(projects)
}

#[derive(serde::Serialize)]
pub(crate) struct Mount<'a> {
    #[serde(rename = "type")]
    pub kind: &'a str,
    pub name: Option<&'a str>,
    pub source: &'a str,
    pub destination: &'a str,
    pub mode: &'a str,
    pub rw: Option<bool>,
}

pub(crate) fn mounts(detail: &Value) -> Vec<Mount<'_>> {
    let mut result = vec![];
    let mut seen = std::collections::HashSet::new();
    for entry in detail["Mounts"].as_array().into_iter().flatten() {
        let Some(destination) = entry["Destination"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let kind = entry["Type"].as_str().unwrap_or_default();
        let source = entry["Source"].as_str().unwrap_or_default();
        if kind != "tmpfs" && source.is_empty() {
            continue;
        }
        seen.insert(destination);
        result.push(Mount {
            kind,
            name: entry["Name"].as_str(),
            source,
            destination,
            mode: entry["Mode"].as_str().unwrap_or_default(),
            rw: entry["RW"].as_bool(),
        });
    }
    for (dst, value) in detail["Tmpfs"].as_object().into_iter().flatten() {
        if !dst.is_empty()
            && let Some(mode) = value.as_str()
            && !seen.contains(dst.as_str())
        {
            result.push(Mount {
                kind: "tmpfs",
                name: None,
                source: "",
                destination: dst,
                mode,
                rw: None,
            });
        }
    }
    result
}

pub(crate) type Services = IndexMap<String, Vec<Container>>;
type Snapshot = (Option<&'static str>, Result<Projects, String>);
pub(crate) fn read(
    signal: &std::sync::atomic::AtomicUsize,
    global: bool,
    provider: bool,
    timings: &output::Timings,
) -> Option<Snapshot> {
    let engine = Engine::new(signal)?;
    let name = if provider { engine.provider() } else { None };
    Some((name, scan(&engine, global, timings, false)))
}

pub(crate) fn provider(signal: &std::sync::atomic::AtomicUsize) -> Option<&'static str> {
    Engine::new(signal)?.provider()
}
