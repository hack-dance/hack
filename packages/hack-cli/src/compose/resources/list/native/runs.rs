mod mapping;
use super::*;
use crate::{
    authored,
    compose::Compose,
    config, inputs,
    project::Project,
    saved::{Directory, Record, Selection},
};
use hack_runtime_core::{Candidate, Hex};
use sha2::{Digest, Sha256};
use std::fs;

fn text(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
}
fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

struct Run {
    id: String,
    root: PathBuf,
    dir: PathBuf,
    home: PathBuf,
    branch: Option<String>,
    namespace: String,
    authored: bool,
}

impl Run {
    fn read(id: String, base: &Path, home: &Path, authored: bool) -> Option<Option<Self>> {
        let path = base.join(&id);
        let held = Directory::hold(&path, true)?;
        let state = Record::registry(&path.join("state.json"), 1024 * 1024)?;
        let doc: Value = serde_json::from_slice(state.contents()).ok()?;
        let source = if doc["review"].is_object() {
            &doc["review"]["provenance"]
        } else {
            &doc
        };
        if source["run"] != id {
            return None;
        }
        if doc["phase"] == "removed"
            && doc["resources"].as_object().is_some_and(|map| {
                map.values().all(|r| {
                    if authored {
                        r["phase"] == "removed"
                    } else {
                        r["phase"] == "absent"
                            || (r["phase"] == "released" && r["cache"].is_object())
                    }
                })
            })
            && inputs::absent(&path.join("state.pending"))
        {
            return Some(None);
        }
        let owner = Record::read(&path.join("inventory-owner.json"), 16_384)?;
        let data: Value = serde_json::from_slice(owner.contents()).ok()?;
        if data["version"] != 1 || data["run"] != id {
            return None;
        }
        let root = PathBuf::from(text(&data["projectRoot"])?);
        let dir = PathBuf::from(text(&data["projectDir"])?);
        if !root.is_absolute()
            || !(dir == root.join(".hack") || (!authored && dir == root.join(".dev")))
        {
            return None;
        }
        let branch = match data.get("branch")? {
            Value::Null => None,
            v => Some(
                text(v)
                    .filter(|s| s.encode_utf16().count() <= 256)?
                    .to_owned(),
            ),
        };
        let mut hash = Sha256::new();
        if branch.is_some() {
            hash.update(b"hack-native-branch-namespace-v1\0");
        }
        hash.update(root.as_os_str().as_encoded_bytes());
        if let Some(branch) = &branch {
            hash.update([0]);
            hash.update(branch);
        }
        let namespace = format!("{:x}", Hex(hash.finalize()));
        if source["namespace"] != namespace {
            return None;
        }
        owner.unchanged()?;
        state.registry_unchanged()?;
        held.check()?;
        Some(Some(Self {
            id,
            home: home.to_owned(),
            root,
            dir,
            namespace,
            branch,
            authored,
        }))
    }

    fn project(&self) -> Option<(Project, Owner)> {
        let project = Project::exact(&self.root, &self.dir)?;
        let name = if self.authored {
            let inputs = inputs::Authored::from_root(&self.root)?;
            let data: Value = serde_json::from_str(&inputs.text).ok()?;
            text(&data["name"])?.to_owned()
        } else {
            let cfg = config::legacy::read(&self.dir)?.ok()?;
            let raw = inputs::document(&self.dir.join("docker-compose.yml"))??;
            if !inputs::ordinary_yaml(&raw) {
                return None;
            }
            Compose::from_document(&project, cfg, &serde_yaml_ng::from_str(&raw).ok()?)?.name
        };
        Some((
            project,
            Owner {
                project: name,
                checkout: Some(self.root.clone()),
                branch: self.branch.clone(),
                detached: false,
            },
        ))
    }

    fn observe(
        &self,
        runtime: &Runtime<'_>,
        project: &Project,
        owner: &Owner,
        started: Instant,
    ) -> Option<(bool, Vec<Row>)> {
        let budget = || Duration::from_secs(12).saturating_sub(started.elapsed());
        let mut rows = vec![];
        let mut container = |service: &str, id: &str, state: &str| {
            let mut row = Row::new(
                "native",
                "container",
                id,
                vec![owner.clone()],
                Some(
                    "Native containers are managed by their graph. Use the project lifecycle or Doctor.",
                ),
            );
            row.name = service.to_owned();
            row.state = Some(state.into());
            rows.push(row);
        };
        if self.authored {
            let mut candidate = Candidate::discover_installed(&self.home).ok()?;
            candidate.executable = runtime.binary.clone();
            let saved = Selection::read(project, &self.home, self.branch.as_deref(), &candidate)?;
            if saved.run.as_deref() != Some(&self.id) {
                return None;
            }
            let value = runtime.read(
                &[
                    "graph", "native", "control", "--run-id", &self.id, "--action", "observe",
                    "--json",
                ],
                Some(&self.root),
                budget(),
            )?;
            for (service, id, state) in authored::inventory(&saved, &self.id, value)? {
                container(&service, &id, state);
            }
            return Some((true, rows));
        }
        let (file, mapping) = self.mapped()?;
        let data = runtime.read(
            &["graph", "status", "--run-id", &self.id, "--json"],
            Some(&self.root),
            budget(),
        )?;
        let receipt = &data["receipt"];
        if data["journal_incomplete"] != false
            || receipt["run"] != self.id
            || receipt["namespace"] != self.namespace
            || receipt["owner"] != mapping["owner"]
            || receipt["plan_id"] != mapping["planId"]
            || !data["observations"].is_object()
        {
            return None;
        }
        let phase = text(&receipt["phase"])?;
        let resources = receipt["resources"].as_object()?;
        for value in resources.values() {
            if !value.is_object() {
                return None;
            }
            if value["kind"] != "container" {
                continue;
            }
            let name = text(&value["key"])?;
            let state = text(&data["observations"][format!("container:{name}")]["state"])?;
            if let Some(id) = value["id"].as_str() {
                if !hex(id, 64) {
                    return None;
                }
                container(name, id, state);
            } else if !value.get("id")?.is_null() {
                return None;
            }
        }
        if rows.len() > 32 {
            return None;
        }
        let mut observed = true;
        if !receipt["relay_startup"].is_null()
            && matches!(phase, "ready-observed" | "sleeping" | "idle-sleeping")
        {
            let status = runtime.read(
                &["graph", "owner-status", "--run-id", &self.id, "--json"],
                Some(&self.root),
                budget(),
            );
            observed = status.is_some_and(|v| {
                v["ok"] == true
                    && v["run"] == self.id
                    && v["plan"] == mapping["planId"]
                    && v["phase"] == phase
                    && v["foreground_alive"] == true
                    && v["runtime_verified"] == true
            });
        }
        if observed {
            for resource in resources.values() {
                let (kind, key) = if resource["kind"] == "network" {
                    ("network", "name")
                } else {
                    ("image", "image")
                };
                let Some(name) = text(&resource[key]) else {
                    continue;
                };
                let mut row = Row::new(
                    "native",
                    kind,
                    name,
                    vec![owner.clone()],
                    Some("Referenced by a native graph."),
                );
                row.state = text(&resource["phase"]).map(String::from);
                rows.push(row);
            }
        }
        file.unchanged()?;
        project.unchanged().then_some((observed, rows))
    }
}

fn directory(home: &Path, authored: bool, runs: &mut Vec<Run>, missing: &mut u32) -> Option<()> {
    let mut base = home.to_owned();
    let mut held = vec![];
    for name in [
        ".hack-local",
        "run",
        if authored { "native-graphs" } else { "graphs" },
    ] {
        base.push(name);
        if inputs::absent(&base) {
            return Some(());
        }
        held.push(Directory::hold(&base, true)?);
    }
    let mut complete = true;
    let mut found = vec![];
    for (i, item) in fs::read_dir(&base).ok()?.enumerate() {
        if i >= 64 {
            complete = false;
            break;
        }
        let entry = item.ok()?;
        let Some(name) = entry.file_name().into_string().ok().filter(|n| hex(n, 32)) else {
            complete = false;
            continue;
        };
        if !entry.file_type().ok()?.is_dir() {
            complete = false;
            continue;
        }
        match Run::read(name, &base, home, authored) {
            Some(Some(scope)) => found.push(scope),
            Some(None) => {}
            None => *missing += 1,
        }
    }
    for dir in held {
        dir.check()?;
    }
    runs.extend(found);
    complete.then_some(())
}

pub(super) fn projects(runtime: &Runtime<'_>, rows: &mut Rows, scan: &mut Scan, started: Instant) {
    if inputs::absent(&runtime.home) {
        return;
    }
    let mut missing = 0;
    let mut runs = vec![];
    for authored in [false, true] {
        if runtime
            .home
            .canonicalize()
            .ok()
            .and_then(|home| directory(&home, authored, &mut runs, &mut missing))
            .is_none()
        {
            scan.issues
                .insert("The native run directories could not be fully scanned.".into());
        }
    }
    if missing != 0 {
        scan.issues.insert(format!(
            "{missing} native run(s) have a missing or unverifiable checkout receipt."
        ));
    }
    for run in runs {
        if started.elapsed() >= Duration::from_secs(12)
            || interrupted_exit(runtime.signal).is_some()
        {
            break;
        }
        let Some((project, owner)) = run.project() else {
            scan.issues
                .insert("A native run’s checkout or project name could not be read.".into());
            continue;
        };
        scan.owners.insert(run.id.clone(), owner.clone());
        let Some((complete, items)) = run.observe(runtime, &project, &owner, started) else {
            scan.issues
                .insert("One or more native runs could not be observed.".into());
            continue;
        };
        if !complete {
            scan.issues
                .insert("One or more native runs could not be fully observed.".into());
        }
        for item in items {
            rows.add(item);
        }
    }
    if started.elapsed() >= Duration::from_secs(12) {
        scan.issues
            .insert("Native run observation exceeded its time budget.".into());
    }
}
