use super::*;
use serde::{Serializer, ser::SerializeMap};

/// JSON object order participates in the stored proof. In particular,
/// service declarations and simple properties follow the YAML source,
/// not alphabetical order. Storage is appended after network attachments.
struct Ordered<'a, T>(Vec<(&'a str, T)>);
impl<T: Serialize> Serialize for Ordered<'_, T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (name, value) in &self.0 {
            m.serialize_entry(name, value)?;
        }
        m.end()
    }
}
fn position(plan: &Plan, path: &str) -> Option<(usize, usize)> {
    plan.fields
        .iter()
        .find(|f| f.document == COMPOSE && f.pointer == path)
        .filter(|f| f.line > 0)
        .map(|f| (f.line, f.column))
}
fn index(name: &str) -> u32 {
    name.parse::<u32>()
        .ok()
        .filter(|i| i.to_string() == name)
        .unwrap_or(u32::MAX)
}
#[derive(Serialize)]
struct Mount<'a> {
    storage: &'a str,
    target: &'a str,
    access: &'a str,
}
#[derive(Serialize)]
struct Service<'a> {
    #[serde(flatten)]
    values: Ordered<'a, &'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    networks: Option<&'a Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    mounts: Vec<Mount<'a>>,
}
#[derive(Serialize)]
struct Candidate<'a> {
    schema_version: u8,
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    runtime: Option<&'a Value>,
    services: Ordered<'a, Service<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    networks: Option<&'a Value>,
    storage: &'a Value,
}
fn service<'a>(plan: &'a Plan, name: &str, v: &'a Value) -> Option<Service<'a>> {
    let mut ordered = Vec::new();
    for (key, val) in v.as_object()? {
        let source = match key.as_str() {
            "mounts" | "networks" => continue,
            "working_directory" => "working_dir",
            "image" | "command" | "entrypoint" | "init" | "pull_policy" => key,
            _ => return None,
        };
        let p = position(plan, &format!("/services/{name}/{source}"))?;
        ordered.push((p, key.as_str(), val));
    }
    ordered.sort_by_key(|entry| entry.0);
    let mounts = plan
        .layout
        .services
        .get(name)?
        .iter()
        .map(|m| Mount {
            target: &m.target,
            storage: &m.storage,
            access: if m.read_only {
                "read-only"
            } else {
                "read-write"
            },
        })
        .collect();
    Some(Service {
        values: Ordered(ordered.into_iter().map(|(_, k, v)| (k, v)).collect()),
        networks: v.get("networks"),
        mounts,
    })
}
pub(super) fn candidate(plan: &Plan) -> Option<Vec<u8>> {
    let v = &plan.candidate;
    if !only(
        v,
        &[
            "schema_version",
            "name",
            "runtime",
            "services",
            "networks",
            "storage",
        ],
    ) || plan.networks().len() != 1
        || !plan.eligible()
    {
        return None;
    }
    let mut services = Vec::new();
    for (name, svc) in v["services"].as_object()? {
        services.push((
            (index(name), position(plan, &format!("/services/{name}"))?),
            name.as_str(),
            service(plan, name, svc)?,
        ));
    }
    services.sort_by_key(|entry| entry.0);
    let data = Candidate {
        schema_version: 1,
        name: &plan.layout.project,
        runtime: v.get("runtime"),
        services: Ordered(services.into_iter().map(|(_, n, s)| (n, s)).collect()),
        networks: v.get("networks"),
        storage: v.get("storage")?,
    };
    let bytes = serde_json::to_vec(&data).ok()?;
    (serde_json::from_slice::<Value>(&bytes).ok()?.eq(v)).then_some(bytes)
}
