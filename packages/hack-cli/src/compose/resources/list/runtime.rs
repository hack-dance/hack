use super::*;
use crate::{
    compose::inventory::{self, Container},
    saved::Record,
};
fn mounts(detail: &Value) -> Vec<Value> {
    inventory::mounts(detail)
        .into_iter()
        .map(|m| json!({"name":m.name,"destination":m.destination,"type":m.kind}))
        .collect()
}

fn branch(dir: &Path, project: &str) -> Option<String> {
    let state = Record::registry(&dir.join(".internal/runtime-state.json"), 1024 * 1024)?;
    let doc = serde_json::from_slice::<Value>(state.contents()).ok()?;
    let entry = doc["entries"].as_array()?.iter().find(|e| {
        e["composeProject"]
            .as_str()
            .is_some_and(|s| s.trim() == project)
            && e["updatedAt"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
    })?;
    state.registry_unchanged()?;
    Some(entry["launchBranch"].as_str()?.to_owned())
}

struct Item {
    row: Row,
    dir: Option<PathBuf>,
    attachments: Vec<(&'static str, String)>,
}

impl Item {
    fn read(item: Container, service: &str) -> Self {
        let Container {
            id,
            dir,
            base,
            detail,
            labels,
        } = item;
        let mut row = Row::new("compose", "container", &id, vec![], None);
        row.name = base["Names"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(service)
            .into();
        row.state = Some(base["State"].as_str().unwrap_or_default().into());
        row.ports = Some(base["Ports"].as_str().unwrap_or_default().into());
        let detail = &detail;
        let mounts = mounts(detail);
        let mut attachments = vec![];
        for mount in &mounts {
            if mount["type"] == "volume"
                && let Some(name) = mount["name"].as_str().filter(|n| !n.is_empty())
            {
                attachments.push(("volume", name.into()));
            }
        }
        for (key, item) in detail["NetworkSettings"]["Networks"]
            .as_object()
            .into_iter()
            .flatten()
        {
            if item.is_object() {
                attachments.push(("network", key.clone()));
            }
        }
        if let Some(name) = detail["Config"]["Image"].as_str().filter(|s| !s.is_empty()) {
            attachments.push(("image", name.into()));
        }
        row.mounts = Some(mounts);
        row.labels = Some(labels);

        Self {
            row,
            dir,
            attachments,
        }
    }

    fn write(
        self,
        rows: &mut Rows,
        index: &References,
        daemon: Option<&str>,
        project: &str,
        global: bool,
        down: bool,
    ) {
        let Self {
            mut row,
            dir,
            attachments,
        } = self;
        let root = dir.as_deref().filter(|p| p.is_absolute()).and_then(|d| {
            if index.checkouts.contains_key(d) {
                Some(d)
            } else {
                d.parent()
            }
        });
        let name = root.and_then(|p| index.checkouts.get(p));
        let data = json!({"id":row.id,"labels":row.labels});
        let proof = daemon.and_then(|d| Proof::load(d, "container", &row.id, &data));
        if !global && name.is_none() && proof.is_none() {
            return;
        }
        let owner = match &proof {
            Some(p) => Owner::recorded(p, p.detachment(index).detached),
            None => Owner {
                project: name.map(String::as_str).unwrap_or(project).into(),
                checkout: root.map(Path::to_owned),
                branch: name.and_then(|_| branch(dir.as_deref()?, project)),
                detached: false,
            },
        };
        row.labels = Some(labels(
            &data,
            &[resource::PROJECT, resource::SERVICE, resource::WORKING_DIR],
        ));
        row.owners.push(owner.clone());
        row.refusal = if !row.state.as_deref().is_some_and(stopped) {
            Some("The container is running or its stopped state is unverified.".into())
        } else if proof.is_none() {
            Some("No matching Hack launch receipt.".into())
        } else if !down {
            Some("The Compose project has another active container or unverified state.".into())
        } else {
            None
        };
        rows.add(row);
        for (kind, name) in attachments {
            rows.add(Row::new(
                "compose",
                kind,
                &name,
                vec![owner.clone()],
                Some("Referenced by an observed container."),
            ));
        }
    }
}
type Services = IndexMap<String, Vec<Item>>;

pub(super) fn collect(
    rows: &mut Rows,
    engine: &Engine<'_>,
    index: &References,
    daemon: Option<&str>,
) -> bool {
    let Ok(projects) = inventory::projects(engine, true) else {
        return false;
    };
    let home = settings::home();
    for (project, group) in projects {
        let mut services = Services::new();
        for (service, members) in group {
            let items = members
                .into_iter()
                .map(|item| Item::read(item, &service))
                .collect();
            services.insert(service, items);
        }
        let root = services
            .values()
            .flatten()
            .next()
            .and_then(|i| i.dir.clone());
        let global = root
            .as_ref()
            .zip(home.as_ref())
            .is_some_and(|(d, p)| d.starts_with(p));
        if let Some(dir) = root.as_deref().filter(|p| p.is_absolute()) {
            lifecycle::append(&mut services, &project, dir, engine.signal);
        }
        let down = services
            .values()
            .flatten()
            .all(|i| i.row.state.as_deref().is_some_and(stopped));
        for item in services.into_values().flatten() {
            item.write(rows, index, daemon, &project, global, down);
        }
    }
    true
}
mod lifecycle;
