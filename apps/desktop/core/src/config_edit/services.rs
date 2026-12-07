//! Config › Services and routes in a native `hack.config.json`: one row per
//! workload with its image, its route and what it depends on, and the text
//! patches the row editor writes.
//!
//! The shape follows the native schema (`packages/config-compiler`): a
//! service has no `ports` of its own, so the port shown is its route's
//! `routes.http.<name>.port`; a dependency is `{ service, condition }` (or
//! `{ job, condition }`); `restart` is `{ kind }`.

use serde_json::{Value, json};

use super::{
    json::{JsonPath, Node},
    lifecycle::Command,
    patch::Op,
};

/// The restart kinds a service can name, in the order the form lists them.
pub const RESTART: [&str; 4] = ["no", "always", "unless-stopped", "on-failure"];

/// A route that serves a workload: `routes.http.<key>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub key: String,
    pub hostname: Option<String>,
    pub port: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    /// A job runs to completion; the form lists it but edits only services.
    pub job: bool,
    pub image: Option<String>,
    /// Built from source rather than pulled: the form shows it, Source edits.
    pub build: bool,
    pub command: Option<Command>,
    /// `restart.kind`, when written as the form writes it.
    pub restart: Option<String>,
    /// Workloads it waits for, by name, in file order.
    pub depends: Vec<String>,
    /// The first route to this workload, if any.
    pub route: Option<Route>,
    /// Keys declared under `environment`.
    pub env: usize,
}

/// Every service, then every job, in file order.
pub fn read(root: &Node) -> Vec<Row> {
    let routes = routes(root);
    let mut rows = Vec::new();
    for (group, job) in [("/services", false), ("/jobs", true)] {
        for member in root
            .get(&JsonPath::parse(group))
            .map(Node::members)
            .unwrap_or_default()
        {
            let node = &member.value;
            let text = |pointer: &str| {
                node.get(&JsonPath::parse(pointer))
                    .and_then(Node::as_str)
                    .map(ToOwned::to_owned)
            };
            rows.push(Row {
                name: member.key.clone(),
                job,
                image: text("/image"),
                build: node.get(&JsonPath::parse("/build")).is_some(),
                command: command(node.get(&JsonPath::parse("/command"))),
                restart: text("/restart/kind"),
                depends: node
                    .get(&JsonPath::parse("/depends_on"))
                    .map(Node::items)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|item| {
                        item.get(&JsonPath::parse("/service"))
                            .or_else(|| item.get(&JsonPath::parse("/job")))
                            .and_then(Node::as_str)
                            .map(ToOwned::to_owned)
                    })
                    .collect(),
                route: routes
                    .iter()
                    .find(|(service, _)| *service == member.key)
                    .map(|(_, route)| route.clone()),
                env: node
                    .get(&JsonPath::parse("/environment"))
                    .map_or(0, |env| env.members().len()),
            });
        }
    }
    rows
}

/// `routes.http` entries as (service, route), in file order.
fn routes(root: &Node) -> Vec<(String, Route)> {
    root.get(&JsonPath::parse("/routes/http"))
        .map(Node::members)
        .unwrap_or_default()
        .iter()
        .filter_map(|member| {
            let node = &member.value;
            let service = node
                .get(&JsonPath::parse("/service"))
                .and_then(Node::as_str)?
                .to_owned();
            Some((
                service,
                Route {
                    key: member.key.clone(),
                    hostname: node
                        .get(&JsonPath::parse("/hostname"))
                        .and_then(Node::as_str)
                        .map(ToOwned::to_owned),
                    port: node
                        .get(&JsonPath::parse("/port"))
                        .and_then(|port| port.to_value().as_u64())
                        .and_then(|port| u16::try_from(port).ok()),
                },
            ))
        })
        .collect()
}

fn command(node: Option<&Node>) -> Option<Command> {
    let node = node?;
    if let Some(exec) = node.get(&JsonPath::parse("/exec")) {
        return Some(Command::Program(
            exec.items()
                .iter()
                .map(|item| item.as_str().unwrap_or_default().to_owned())
                .collect(),
        ));
    }
    node.get(&JsonPath::parse("/shell"))
        .and_then(Node::as_str)
        .map(|shell| Command::Shell(shell.to_owned()))
}

fn service(name: &str) -> JsonPath {
    JsonPath::parse("/services").key(name.to_owned())
}

/// One field of a service row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Field {
    Image(String),
    Command(Command),
    /// A restart kind from [`RESTART`].
    Restart(String),
    Hostname(String),
    Port(u16),
}

/// The ops that set `field` on `row`. Route fields need a route: `None`
/// when the row has none (the form offers Source for that).
pub fn set(row: &Row, field: Field) -> Option<Vec<Op>> {
    let path = service(&row.name);
    // Picking the kind it already has changes nothing, so the fields that
    // kind carries (`max_retries` for on-failure) stay.
    if let Field::Restart(kind) = &field
        && row.restart.as_deref() == Some(kind.as_str())
    {
        return Some(Vec::new());
    }
    // An emptied command means the image's own: drop the override rather
    // than write one the compiler refuses.
    if let Field::Command(command) = &field
        && command.line().trim().is_empty()
    {
        return Some(if row.command.is_some() {
            vec![Op::Remove {
                path: path.key("command"),
            }]
        } else {
            Vec::new()
        });
    }
    Some(vec![match field {
        Field::Image(image) => Op::Set {
            path: path.key("image"),
            value: Value::String(image),
        },
        Field::Command(command) => Op::Set {
            path: path.key("command"),
            value: match command {
                Command::Program(args) => json!({ "exec": args }),
                Command::Shell(line) => json!({ "shell": line }),
            },
        },
        Field::Restart(kind) => Op::Set {
            path: path.key("restart"),
            value: json!({ "kind": kind }),
        },
        Field::Hostname(hostname) => Op::Set {
            path: route(row)?.key("hostname"),
            value: Value::String(hostname),
        },
        Field::Port(port) => Op::Set {
            path: route(row)?.key("port"),
            value: Value::from(port),
        },
    }])
}

fn route(row: &Row) -> Option<JsonPath> {
    let key = &row.route.as_ref()?.key;
    Some(JsonPath::parse("/routes/http").key(key.clone()))
}

/// Add a dependency on `target` (a service, or a job when `job`). Started
/// is the condition a service needs at least; completed is the only one a
/// job has.
pub fn depend(root: &Node, row: &Row, target: &str, job: bool) -> Op {
    let array = service(&row.name).key("depends_on");
    let value = if job {
        json!({ "job": target, "condition": "completed" })
    } else {
        json!({ "service": target, "condition": "started" })
    };
    match root.get(&array) {
        Some(node) => Op::Insert {
            index: node.items().len(),
            array,
            value,
        },
        None => Op::Set {
            path: array,
            value: Value::Array(vec![value]),
        },
    }
}

/// Remove the dependency at `index`.
pub fn undepend(row: &Row, index: usize) -> Op {
    Op::Remove {
        path: service(&row.name).key("depends_on").index(index),
    }
}

/// The names a row may still depend on: every other workload it doesn't
/// already, as (name, is a job).
pub fn candidates(rows: &[Row], row: &Row) -> Vec<(String, bool)> {
    rows.iter()
        .filter(|other| other.name != row.name && !row.depends.contains(&other.name))
        .map(|other| (other.name.clone(), other.job))
        .collect()
}

/// Why `text` can't be a route port.
pub fn port_problem(text: &str) -> Option<&'static str> {
    match text.trim().parse::<u16>() {
        Ok(port) if port > 0 => None,
        _ => Some("Use a port from 1 to 65535."),
    }
}

/// A row's value is of a kind the form can show.
pub fn editable(row: &Row) -> bool {
    !row.job
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_edit::json;

    const FILE: &str = r#"{
  "schema_version": 1,
  "name": "storefront",
  "services": {
    "api": { "image": "ghcr.io/storefront/api:dev", "command": { "exec": ["api", "--port", "3000"] },
             "depends_on": [{ "service": "db", "condition": "ready" }], "restart": { "kind": "on-failure" },
             "environment": { "A": { "literal": "1" }, "B": { "literal": "2" } } },
    "db": { "image": "postgres:17" }
  },
  "jobs": { "seed": { "image": "ghcr.io/storefront/api:dev", "command": { "shell": "bun run seed" } } },
  "routes": { "http": { "www": { "service": "api", "port": 3000, "hostname": "api" } } }
}"#;

    fn root() -> Node {
        json::parse(FILE).unwrap()
    }

    #[test]
    fn reads_services_then_jobs_with_their_route() {
        let rows = read(&root());
        let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["api", "db", "seed"]);
        let api = &rows[0];
        assert_eq!(api.image.as_deref(), Some("ghcr.io/storefront/api:dev"));
        assert_eq!(api.depends, ["db"]);
        assert_eq!(api.restart.as_deref(), Some("on-failure"));
        assert_eq!(api.env, 2);
        assert_eq!(
            api.route,
            Some(Route {
                key: "www".into(),
                hostname: Some("api".into()),
                port: Some(3000)
            })
        );
        assert_eq!(
            api.command,
            Some(Command::Program(vec![
                "api".into(),
                "--port".into(),
                "3000".into()
            ]))
        );
        assert!(rows[1].route.is_none() && rows[2].job && !editable(&rows[2]));
    }

    #[test]
    fn fields_write_the_native_shape() {
        let rows = read(&root());
        let api = &rows[0];
        assert_eq!(
            set(api, Field::Restart("always".into())).unwrap(),
            [Op::Set {
                path: JsonPath::parse("/services/api/restart"),
                value: json!({ "kind": "always" })
            }]
        );
        assert_eq!(
            set(api, Field::Port(8080)).unwrap(),
            [Op::Set {
                path: JsonPath::parse("/routes/http/www/port"),
                value: json!(8080)
            }]
        );
        assert_eq!(
            set(api, Field::Command(Command::Shell("api serve".into()))).unwrap(),
            [Op::Set {
                path: JsonPath::parse("/services/api/command"),
                value: json!({ "shell": "api serve" })
            }]
        );
        // Picking the current restart kind keeps what it carries.
        assert!(
            set(api, Field::Restart("on-failure".into()))
                .unwrap()
                .is_empty()
        );
        // Clearing the command removes the override.
        assert_eq!(
            set(api, Field::Command(Command::Program(Vec::new()))).unwrap(),
            [Op::Remove {
                path: JsonPath::parse("/services/api/command")
            }]
        );
        assert!(
            set(&rows[1], Field::Command(Command::Shell("  ".into())))
                .unwrap()
                .is_empty()
        );
        // No route: the route fields have nowhere to go.
        assert!(set(&rows[1], Field::Hostname("db".into())).is_none());
    }

    #[test]
    fn dependencies_add_with_a_condition_and_remove_by_index() {
        let tree = root();
        let rows = read(&tree);
        let api = &rows[0];
        assert_eq!(
            depend(&tree, api, "seed", true),
            Op::Insert {
                array: JsonPath::parse("/services/api/depends_on"),
                index: 1,
                value: json!({ "job": "seed", "condition": "completed" })
            }
        );
        let db = &rows[1];
        assert_eq!(
            depend(&tree, db, "api", false),
            Op::Set {
                path: JsonPath::parse("/services/db/depends_on"),
                value: json!([{ "service": "api", "condition": "started" }])
            }
        );
        assert_eq!(
            undepend(api, 0),
            Op::Remove {
                path: JsonPath::parse("/services/api/depends_on/0")
            }
        );
        assert_eq!(candidates(&rows, api), [("seed".to_owned(), true)]);
        assert!(port_problem("0").is_some() && port_problem("3000").is_none());
    }
}
