//! Public project listing schema. Docker inspect output is private, so
//! select individual public fields and never serialize the raw record.
use super::{Runtime, inventory, state::Member};
use serde::{Serialize, Serializer};
use serde_json::Value;
fn working_dir(value: &inventory::Container) -> Option<&str> {
    value.dir.as_deref().and_then(std::path::Path::to_str)
}

#[derive(Serialize)]
struct Network<'a> {
    name: &'a str,
    ip_address: Option<&'a str>,
    gateway: Option<&'a str>,
    aliases: Vec<&'a str>,
}
fn networks(detail: &Value) -> Vec<Network<'_>> {
    detail["NetworkSettings"]["Networks"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, v)| v.is_object())
        .map(|(name, entry)| Network {
            name,
            ip_address: entry["IPAddress"].as_str(),
            gateway: entry["Gateway"].as_str(),
            aliases: entry["Aliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect(),
        })
        .collect()
}
#[derive(Serialize)]
struct Container<'a> {
    id: &'a str,
    state: &'a str,
    status: &'a str,
    name: &'a str,
    ports: &'a str,
    working_dir: Option<&'a str>,
    started_at: Option<&'a str>,
    image: Option<&'a str>,
    labels: &'a Value,
    mounts: Vec<inventory::Mount<'a>>,
    networks: Vec<Network<'a>>,
}
impl<'a> From<&'a inventory::Container> for Container<'a> {
    fn from(value: &'a inventory::Container) -> Self {
        let field = |name: &str| value.base[name].as_str().unwrap_or_default();
        Self {
            id: &value.id,
            state: field("State"),
            status: field("Status"),
            name: field("Names"),
            ports: field("Ports"),
            working_dir: working_dir(value),
            started_at: Member::read(value).started,
            image: value.detail["Config"]["Image"].as_str(),
            labels: &value.labels,
            mounts: inventory::mounts(&value.detail),
            networks: networks(&value.detail),
        }
    }
}
#[derive(Serialize)]
struct Service<'a> {
    service: &'a str,
    containers: Vec<Container<'a>>,
}
#[derive(Serialize)]
struct Project<'a> {
    project: &'a str,
    working_dir: Option<&'a str>,
    services: Vec<Service<'a>>,
}
impl Serialize for Runtime {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let services = self
            .services
            .iter()
            .map(|(name, rows)| Service {
                service: name,
                containers: rows.iter().map(Container::from).collect(),
            })
            .collect();
        Project {
            project: &self.project,
            working_dir: self
                .services
                .values()
                .flatten()
                .next()
                .and_then(working_dir),
            services,
        }
        .serialize(serializer)
    }
}
