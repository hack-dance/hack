//! Read-only inventory. Only fingerprints backed by a launch receipt
//! supply an owner when a checkout is no longer registered. Display rows
//! are never authorization to mutate a Docker or Native resource.
use super::{Engine, Proof, References, engine, resource, stopped};
use crate::{
    cli::Invocation,
    output,
    process::{QuitSignals, interrupted_exit},
    settings,
};
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicUsize,
};

mod native;
mod runtime;

#[derive(Clone, Serialize)]
struct Owner {
    project: String,
    checkout: Option<PathBuf>,
    branch: Option<String>,
    detached: bool,
}
impl Owner {
    fn recorded(proof: &Proof, detached: bool) -> Self {
        let r = &proof.receipt;
        Self {
            project: r.project.clone(),
            checkout: Some(PathBuf::from(&r.checkout)),
            branch: r.branch.clone(),
            detached,
        }
    }
    fn same(&self, other: &Self) -> bool {
        self.project == other.project
            && self.checkout == other.checkout
            && self.branch == other.branch
    }
}

#[derive(Serialize)]
struct Row {
    id: String,
    name: String,
    kind: &'static str,
    backend: &'static str,
    owners: Vec<Owner>,
    bytes: Option<u64>,
    state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    labels: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mounts: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ports: Option<String>,
    refusal: Option<String>,
}

impl Row {
    fn new(
        backend: &'static str,
        kind: &'static str,
        id: &str,
        owners: Vec<Owner>,
        reason: Option<&str>,
    ) -> Self {
        Self {
            backend,
            kind,
            id: id.into(),
            name: id.into(),
            owners,
            bytes: None,
            state: None,
            labels: None,
            mounts: None,
            ports: None,
            refusal: reason.map(String::from),
        }
    }
}

#[derive(Default)]
struct Rows(IndexMap<(&'static str, &'static str, String), Row>);

impl Rows {
    fn add(&mut self, mut row: Row) {
        let key = (row.backend, row.kind, row.id.clone());
        if let Some(prior) = self.0.get_mut(&key) {
            let mut owners = std::mem::take(&mut prior.owners);
            for owner in row.owners {
                if let Some(slot) = owners.iter_mut().find(|existing| existing.same(&owner)) {
                    *slot = owner;
                } else {
                    owners.push(owner);
                }
            }
            row.owners = owners;
            row.refusal = prior.refusal.take().or(row.refusal);
            *prior = row;
        } else {
            self.0.insert(key, row);
        }
    }
}

fn labels(row: &Value, names: &[&str]) -> Value {
    let mut map = serde_json::Map::new();
    for &k in names {
        map.insert(k.into(), json!(row["labels"][k].as_str()));
    }
    Value::Object(map)
}

fn volume(
    rows: &mut Rows,
    id: &str,
    data: &Value,
    proof: Option<&Proof>,
    index: &References,
    linked: Option<&Value>,
) -> bool {
    let mut row = Row::new("compose", "volume", id, vec![], None);
    row.labels = Some(labels(data, &[resource::PROJECT, resource::LOGICAL]));
    if let Some(proof) = proof {
        let evidence = proof.detachment(index);
        row.owners.push(Owner::recorded(proof, evidence.detached));
        row.refusal = if linked.is_none_or(|r| r["Links"] != "0") {
            Some("Referenced by a container or reference count is unavailable.".into())
        } else {
            (!evidence.detached).then_some(evidence.reason)
        };
    } else {
        row.refusal=Some("No Hack launch receipt. Use hack down from the owning project to stop it and review its retained volumes.".into());
    }
    rows.add(row);
    proof.is_some()
}

fn compose(rows: &mut Rows, engine: &Engine<'_>) -> bool {
    let daemon = engine.daemon();
    let index = References::read(engine.signal);
    let table = engine
        .read(&[
            "system",
            "df",
            "-v",
            "--format",
            r#"{"Volumes":{{json .Volumes}},"Images":{{json .Images}}}"#,
        ])
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(Value::is_object);
    let volumes = engine.read(&[
        "volume",
        "ls",
        "--filter",
        "label=com.docker.compose.project",
        "--format",
        "{{.Name}}",
    ]);
    let mut complete = runtime::collect(rows, engine, &index, daemon.as_deref())
        && table.is_some()
        && volumes.is_some();
    let disk = table.unwrap_or_default();
    let mut sizes = IndexMap::new();
    let mut links = IndexMap::new();
    for v in disk["Volumes"].as_array().into_iter().flatten() {
        if let Some(id) = v["Name"].as_str() {
            sizes.insert(id, v["Size"].as_str().and_then(engine::bytes));
            links.entry(id).or_insert(v);
        }
    }
    let mut images = IndexMap::new();
    for v in disk["Images"].as_array().into_iter().flatten() {
        if let (Some(name), Some(tag)) = (v["Repository"].as_str(), v["Tag"].as_str()) {
            images.insert(
                format!("{name}:{tag}"),
                v["Size"].as_str().and_then(engine::bytes),
            );
        }
    }
    for id in volumes
        .as_deref()
        .and_then(|s| engine::names(s, resource::name))
        .unwrap_or_default()
    {
        let Some(info) = engine.inspect("volume", id) else {
            complete = false;
            continue;
        };
        let proof = daemon
            .as_ref()
            .and_then(|d| Proof::load(d, "volume", id, &info));
        complete &= volume(
            rows,
            id,
            &info,
            proof.as_ref(),
            &index,
            links.get(id).copied(),
        );
    }
    for row in rows.0.values_mut() {
        row.bytes = match row.kind {
            "volume" => sizes.get(row.id.as_str()).copied().flatten(),
            "image" => {
                let tag = if row.id.contains(':') {
                    row.id.clone()
                } else {
                    format!("{}:latest", row.id)
                };
                images.get(&tag).copied().flatten()
            }
            _ => None,
        };
    }
    complete
}

pub fn list(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let engine = Engine::new(signal)?;
    let mut rows = Rows::default();
    let complete = compose(&mut rows, &engine);
    let issues = native::collect(&mut rows, exe, signal);
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    Some(display(cmd.flag("json"), rows, complete, issues))
}
fn display(machine: bool, rows: Rows, complete: bool, issues: Vec<String>) -> io::Result<ExitCode> {
    let items = rows.0.into_values().collect::<Vec<_>>();
    if machine {
        output::result(
            json!({"rows":items,"composeComplete":complete,"nativeComplete":issues.is_empty(),"nativeIssues":issues,"schema":"hack.resources.v1"}),
        )?;
    } else {
        for r in items {
            let bytes = r
                .bytes
                .map_or_else(|| "unknown".to_string(), |n| n.to_string());
            let location = if r.owners.iter().any(|o| o.detached) {
                " · detached"
            } else {
                ""
            };
            let reason = r.refusal.map(|s| format!(" · {s}")).unwrap_or_default();
            output::text(&format!(
                "{} {} {} [{}:{}] · {bytes} bytes{location}{reason}",
                r.backend,
                r.kind,
                json!(r.name),
                r.kind,
                r.id
            ))?;
        }
        for issue in &issues {
            output::text(&format!("Native inventory: {issue}"))?;
        }
        if !complete || !issues.is_empty() {
            output::text("Some resource observations were unavailable.")?;
        }
    }
    Ok(ExitCode::SUCCESS)
}
