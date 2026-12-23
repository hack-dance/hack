//! Validate Compose-owned named volumes. The conversion preview offers
//! retention advice only. Adoption separately proves every Docker identity.
use super::*;

pub(super) fn volume_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Mount {
    pub service: String,
    pub storage: String,
    pub target: String,
    pub read_only: bool,
}
impl Mount {
    fn read(service: &str, v: &Value) -> Option<Self> {
        let (key, target, read_only) = if let Some(s) = v.as_str() {
            let mut parts = s.split(':');
            let key = parts.next()?;
            let target = parts.next()?;
            let mode = parts.next();
            if !matches!(mode, None | Some("ro" | "rw")) || parts.next().is_some() {
                return None;
            }
            (key, target, mode == Some("ro"))
        } else {
            if !only(v, &["type", "source", "target", "read_only"]) || v["type"] != "volume" {
                return None;
            }
            (
                v["source"].as_str()?,
                v["target"].as_str()?,
                v.get("read_only")
                    .unwrap_or(&Value::Bool(false))
                    .as_bool()?,
            )
        };
        if !name(key) || !resources::mount_target(target) {
            return None;
        }
        Some(Self {
            service: service.into(),
            storage: key.into(),
            target: target.into(),
            read_only,
        })
    }
}
pub(super) struct Plan {
    pub project: String,
    pub volumes: BTreeMap<String, String>,
    pub services: BTreeMap<String, Vec<Mount>>,
}
impl Plan {
    pub(super) fn read(cfg: &Value, doc: &Value) -> Option<Self> {
        let project = cfg["name"].as_str()?;
        let src = doc["volumes"].as_object()?;
        if !name(project) || doc["name"] != project || src.is_empty() {
            return None;
        }
        let mut physical = BTreeSet::new();
        let mut volumes = BTreeMap::new();
        for (key, v) in src {
            if !name(key) || !(v.is_null() || only(v, &["name"])) {
                return None;
            }
            let id = match v.get("name") {
                Some(s) => s.as_str()?.to_owned(),
                None => format!("{project}_{key}"),
            };
            if !volume_id(&id) || !physical.insert(id.clone()) {
                return None;
            }
            volumes.insert(key.clone(), id);
        }
        let mut services = BTreeMap::new();
        let mut used = BTreeSet::new();
        for (id, svc) in doc["services"].as_object()? {
            if !name(id) || !svc.is_object() {
                return None;
            }
            let mut mounts = vec![];
            if let Some(raw) = svc.get("volumes") {
                let list = raw.as_array().filter(|a| !a.is_empty())?;
                let mut targets = BTreeSet::new();
                for v in list {
                    let mount = Mount::read(id, v)?;
                    if !volumes.contains_key(&mount.storage)
                        || !targets.insert(mount.target.clone())
                    {
                        return None;
                    }
                    used.insert(mount.storage.clone());
                    mounts.push(mount);
                }
            }
            services.insert(id.to_owned(), mounts);
        }
        (used.len() == volumes.len()).then(|| Self {
            project: project.to_owned(),
            volumes,
            services,
        })
    }
    pub(super) fn project(&self, candidate: &mut Value, fields: &mut Fields) {
        for name in self.volumes.keys() {
            candidate["storage"][name] = json!({"kind":"persistent","scope":"worktree"});
        }
        fields.mark(COMPOSE, "/volumes", "/storage", "exact", true);
        for (name, mounts) in &self.services {
            if mounts.is_empty() {
                continue;
            }
            let from = pointer("/services", name);
            let to = pointer(&mapping::target(candidate, &from), "mounts");
            fields.mark(COMPOSE, &pointer(&from, "volumes"), &to, "exact", true);
            if let Some(svc) = mapping::owner(candidate, name) {
                svc["mounts"] = Value::Array(
                    mounts
                        .iter()
                        .map(|m| {
                            json!({"storage":m.storage,"target":m.target,
                    "access":if m.read_only{"read-only"}else{"read-write"}})
                        })
                        .collect(),
                );
            }
        }
    }
}
