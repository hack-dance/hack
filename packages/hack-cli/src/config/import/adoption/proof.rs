//! Capture a closed set of existing resources. Reconcile inventory,
//! stable resource identities and live bridge membership independently.
use super::{
    probe::{Probe, exact, id, timestamp},
    *,
};
use crate::compose::adoption_protocol;

#[derive(Debug, Eq, PartialEq)]
struct Rows(BTreeMap<String, String>);
impl Rows {
    fn read(
        probe: &mut Probe,
        kind: &str,
        project: &str,
        expected: BTreeSet<String>,
    ) -> Option<Self> {
        let formats = adoption_protocol();
        let mut args = vec![kind, "ls"];
        let format = match kind {
            "volume" => &formats.volume.list,
            "network" => &formats.network.list,
            "container" => {
                args.push("--all");
                &formats.container.list
            }
            _ => return None,
        };
        if kind != "volume" {
            args.push("--no-trunc");
        }
        args.extend(["--format", format]);
        let mut seen = BTreeSet::new();
        let mut rows = BTreeMap::new();
        for row in probe.list(&args)? {
            exact(&row, &["id", "name", "project"])?;
            let key = row["id"].as_str()?;
            let name = row["name"].as_str()?;
            let owner = row["project"].as_str()?;
            if (kind == "volume" && key != name)
                || (kind != "volume" && !id(key))
                || !seen.insert(key.to_owned())
            {
                return None;
            }
            if owner == project || expected.contains(name) {
                if !storage::volume_id(name) || owner != project {
                    return None;
                }
                rows.insert(key.to_owned(), name.to_owned());
            }
        }
        Some(Self(rows))
    }
    fn has(&self, row: &Value, project: &str, container: bool) -> Option<()> {
        let name = self.0.get(row["id"].as_str()?)?;
        let observed = row["name"].as_str()?;
        if (if container {
            observed.strip_prefix('/')?
        } else {
            observed
        }) != name
            || row["project"] != project
            || !(row["native"].is_null() || row["native"] == "")
        {
            return None;
        }
        Some(())
    }
}

#[derive(Eq, PartialEq)]
struct Inventory {
    containers: Rows,
    volumes: Rows,
    networks: Rows,
}
impl Inventory {
    fn read(p: &mut Probe, plan: &Plan) -> Option<Self> {
        let project = &plan.layout.project;
        let containers = plan
            .layout
            .services
            .keys()
            .map(|s| format!("{project}-{s}-1"))
            .collect();
        let volumes = plan.layout.volumes.values().cloned().collect();
        let networks = plan
            .networks()
            .keys()
            .map(|s| format!("{project}_{s}"))
            .collect();
        Some(Self {
            containers: Rows::read(p, "container", project, containers)?,
            volumes: Rows::read(p, "volume", project, volumes)?,
            networks: Rows::read(p, "network", project, networks)?,
        })
    }

    fn volumes(&self, p: &mut Probe, plan: &Plan) -> Option<BTreeMap<String, Volume>> {
        let mut result = BTreeMap::new();
        for key in self.volumes.0.keys() {
            let row = p.one(&[
                "volume",
                "inspect",
                "--format",
                &adoption_protocol().volume.inspect,
                key,
            ])?;
            exact(
                &row,
                &[
                    "id",
                    "name",
                    "project",
                    "native",
                    "storage",
                    "createdAt",
                    "driver",
                    "scope",
                    "mountpoint",
                    "options",
                ],
            )?;
            self.volumes.has(&row, &plan.layout.project, false)?;
            let storage = row["storage"].as_str()?;
            let created_at = row["createdAt"].as_str()?;
            let mountpoint = row["mountpoint"].as_str()?;
            if row["id"] != *key
                || plan.layout.volumes.get(storage)? != key
                || row["driver"] != "local"
                || row["scope"] != "local"
                || !(row["options"].is_null() || only(&row["options"], &[]))
                || !timestamp(created_at)
                || !mountpoint.starts_with('/')
                || mountpoint.contains('\0')
            {
                return None;
            }
            result.insert(
                storage.into(),
                Volume {
                    storage: storage.into(),
                    name: key.clone(),
                    created_at: created_at.into(),
                    mountpoint: mountpoint.into(),
                },
            );
        }
        (result.len() == plan.layout.volumes.len()).then_some(result)
    }
    fn networks(&self, p: &mut Probe, plan: &Plan) -> Option<Bridges> {
        let mut out = Bridges::default();
        let expected = plan.networks();
        for key in self.networks.0.keys() {
            let row = p.one(&[
                "network",
                "inspect",
                "--format",
                &adoption_protocol().network.inspect,
                key,
            ])?;
            exact(
                &row,
                &[
                    "id",
                    "name",
                    "project",
                    "native",
                    "logical",
                    "createdAt",
                    "driver",
                    "scope",
                    "internal",
                    "containers",
                ],
            )?;
            self.networks.has(&row, &plan.layout.project, false)?;
            let logical = row["logical"].as_str()?;
            let created_at = row["createdAt"].as_str()?;
            let internal = *expected.get(logical)?;
            let name = format!("{}_{logical}", plan.layout.project);
            if row["id"] != *key
                || row["name"] != name
                || !timestamp(created_at)
                || row["driver"] != "bridge"
                || row["scope"] != "local"
                || row["internal"] != internal
            {
                return None;
            }
            let network = Network {
                id: key.clone(),
                name,
                created_at: created_at.into(),
                logical: logical.into(),
                internal,
            };
            if out.ids.insert(logical.into(), network).is_some() {
                return None;
            }
            let mut seen = BTreeSet::new();
            let mut members = BTreeSet::new();
            for value in row["containers"].as_array()? {
                let member = value.as_str()?;
                if !seen.insert(member) {
                    return None;
                }
                if member.strip_prefix("ep-").is_some_and(id) {
                    out.transient = true;
                } else {
                    self.containers.0.get(member)?;
                    members.insert(member.to_owned());
                }
            }
            out.members.insert(logical.into(), members);
        }
        (out.ids.len() == expected.len()).then_some(out)
    }
    fn containers(
        &self,
        p: &mut Probe,
        plan: &Plan,
        volumes: &BTreeMap<String, Volume>,
        net: &Bridges,
    ) -> Option<Members> {
        let formats = adoption_protocol();
        let format = if plan.custom() {
            &formats.networks
        } else {
            &formats.container.inspect
        };
        let keys = self
            .containers
            .0
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let mut result = Members::default();
        for logical in net.ids.keys() {
            result.live.insert(logical.clone(), BTreeSet::new());
        }
        for (id, row) in p.inspect(format, &keys)? {
            exact(
                &row,
                &[
                    "id",
                    "name",
                    "project",
                    "native",
                    "service",
                    "number",
                    "oneoff",
                    "running",
                    "workingDir",
                    "configFiles",
                    "mounts",
                    "networks",
                ],
            )?;
            self.containers.has(&row, &plan.layout.project, true)?;
            let name = row["name"].as_str()?.strip_prefix('/')?;
            let service = row["service"].as_str()?;
            let running = row["running"].as_bool()?;
            let dir = plan.root.join(".hack");
            if row["number"] != "1"
                || !matches!(row["oneoff"].as_str(), Some("False" | "false"))
                || row["workingDir"] != dir.to_str()?
                || row["configFiles"] != dir.join("docker-compose.yml").to_str()?
                || plan.custom() && name != format!("{}-{service}-1", plan.layout.project)
            {
                return None;
            }
            mounts(&row["mounts"], plan.layout.services.get(service)?, volumes)?;
            let attachments = plan.attachments(service)?;
            let mut seen = BTreeSet::new();
            for item in row["networks"].as_array()? {
                let logical = item["name"]
                    .as_str()?
                    .strip_prefix(&format!("{}_", plan.layout.project))?;
                let network = net.ids.get(logical)?;
                let declared = attachments.get(logical)?;
                if !seen.insert(logical) || item["id"] != network.id {
                    return None;
                }
                if plan.custom() {
                    exact(item, &["id", "name", "aliases"])?;
                    aliases(&item["aliases"], declared, name, service, running)?;
                } else {
                    exact(item, &["id", "name"])?;
                }
                if running {
                    result.live.get_mut(logical)?.insert(id.clone());
                }
            }
            if seen.len() != attachments.len() {
                return None;
            }
            let container = Container {
                id,
                name: name.into(),
                service: service.into(),
            };
            if result.ids.insert(service.into(), container).is_some() {
                return None;
            }
        }
        (result.ids.len() == plan.layout.services.len()).then_some(result)
    }
}

fn mounts(
    raw: &Value,
    expected: &[storage::Mount],
    volumes: &BTreeMap<String, Volume>,
) -> Option<()> {
    let mut remaining = expected
        .iter()
        .map(|m| (m.target.as_str(), m))
        .collect::<BTreeMap<_, _>>();
    for item in raw.as_array()? {
        exact(item, &["type", "name", "source", "target", "rw"])?;
        let mount = remaining.remove(item["target"].as_str()?)?;
        let volume = volumes.get(&mount.storage)?;
        if item["type"] != "volume"
            || item["name"] != volume.name
            || item["source"] != volume.mountpoint
            || item["rw"] != !mount.read_only
        {
            return None;
        }
    }
    remaining.is_empty().then_some(())
}
fn aliases(
    raw: &Value,
    declared: &[String],
    name: &str,
    service: &str,
    running: bool,
) -> Option<()> {
    if !running && (raw.is_null() || raw.as_array().is_some_and(Vec::is_empty)) {
        return Some(());
    }
    let mut expected = vec![name, service];
    expected.extend(declared.iter().map(String::as_str));
    expected.sort_unstable();
    let mut seen = BTreeSet::new();
    for alias in raw.as_array()? {
        let alias = alias.as_str()?;
        if !storage::volume_id(alias) || !seen.insert(alias) {
            return None;
        }
    }
    seen.into_iter().eq(expected).then_some(())
}
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Volume {
    pub storage: String,
    pub name: String,
    pub created_at: String,
    pub mountpoint: String,
}
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Network {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub logical: String,
    pub internal: bool,
}
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct Container {
    pub id: String,
    pub name: String,
    pub service: String,
}
type Membership = BTreeMap<String, BTreeSet<String>>;
#[derive(Default)]
struct Bridges {
    ids: BTreeMap<String, Network>,
    members: Membership,
    transient: bool,
}
#[derive(Default)]
struct Members {
    ids: BTreeMap<String, Container>,
    live: Membership,
}
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Proof {
    pub engine: String,
    pub volumes: BTreeMap<String, Volume>,
    pub networks: BTreeMap<String, Network>,
    pub containers: BTreeMap<String, Container>,
}
fn engine(p: &mut Probe) -> Option<String> {
    let row = p.one(&[
        "info",
        "--format",
        r#"{"id":{{json .ID}},"os":{{json .OSType}}}"#,
    ])?;
    exact(&row, &["id", "os"])?;
    let id = row["id"].as_str()?;
    (row["os"] == "linux"
        && !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b":._-".contains(&c)))
    .then(|| id.to_owned())
}
pub(super) fn observe(plan: &Plan, signal: &AtomicUsize) -> Option<Proof> {
    let mut p = Probe::new(signal).until(plan.deadline);
    let first = engine(&mut p)?;
    let inventory = Inventory::read(&mut p, plan)?;
    let volumes = inventory.volumes(&mut p, plan)?;
    let mut bridges = inventory.networks(&mut p, plan)?;
    let mut before = inventory.containers(&mut p, plan, &volumes, &bridges)?;
    // Starting/stopping endpoints can briefly appear as ep- placeholders.
    // Re-read only that observation, inside the same deadline and byte budget.
    loop {
        let after = inventory.networks(&mut p, plan)?;
        if after.ids != bridges.ids {
            return None;
        }
        bridges = after;
        let members = inventory.containers(&mut p, plan, &volumes, &bridges)?;
        if members.ids != before.ids {
            return None;
        }
        if !bridges.transient && members.live == before.live {
            if members.live != bridges.members {
                return None;
            }
            break;
        }
        before = members;
    }
    if inventory.volumes(&mut p, plan)? != volumes
        || Inventory::read(&mut p, plan)? != inventory
        || engine(&mut p)? != first
    {
        return None;
    }
    Some(Proof {
        engine: first,
        volumes,
        networks: bridges.ids,
        containers: before.ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_must_be_complete_unique_and_scoped_to_the_actual_network() {
        let check = |v: &Value, live| aliases(v, &["public".into()], "app-web-1", "web", live);
        assert!(check(&json!(["web", "public", "app-web-1"]), true).is_some());
        for raw in [
            json!(["web", "app-web-1"]),
            json!(["public", "app-web-1", "web", "web"]),
            json!(["web", "app-web-1", "other"]),
            Value::Null,
        ] {
            assert!(check(&raw, true).is_none());
        }
        assert!(check(&Value::Null, false).is_some());
        assert!(check(&json!(["web"]), false).is_none());
    }

    #[test]
    fn volume_labels_alone_cannot_authorize_replacement_storage() {
        let specs = [storage::Mount {
            service: "app".into(),
            storage: "cache".into(),
            target: "/data".into(),
            read_only: true,
        }];
        let volumes = BTreeMap::from([(
            "cache".into(),
            Volume {
                storage: "cache".into(),
                name: "app_cache".into(),
                created_at: "2026-01-01T00:00:00Z".into(),
                mountpoint: "/volumes/app_cache".into(),
            },
        )]);
        let original = json!({"type":"volume","name":"app_cache","source":"/volumes/app_cache","target":"/data","rw":false});
        let allowed = |v: &Value| mounts(v, &specs, &volumes).is_some();
        assert!(allowed(&json!([original])));
        assert!(!allowed(&json!([original, original])));
        for (k, value) in [
            ("type", json!("bind")),
            ("name", json!("app_other")),
            ("source", json!("/copy")),
            ("target", json!("/data/other")),
            ("rw", json!(true)),
            ("extra", json!(null)),
        ] {
            let mut changed = original.clone();
            changed[k] = value;
            assert!(!allowed(&json!([changed])));
        }
    }
}
