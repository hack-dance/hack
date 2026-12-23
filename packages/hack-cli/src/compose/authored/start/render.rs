//! Render the private Compose document from the compiler's selected graph.
//! A second render with the prior generation ID decides repeat-start reuse.
use crate::{
    config::GraphPlan,
    saved::compose::{
        build::{self, Declaration, Declarations},
        network, routing, source,
    },
};
use hack_config_compiler::{
    environment::EnvironmentBinding,
    model::{Command, Dependency, Readiness, ServiceCondition, Workload},
    process::{Entrypoint, Restart},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub(super) struct Render<'a> {
    pub plan: &'a GraphPlan,
    pub explicit_overlay: Option<Option<String>>,
    pub root: &'a Path,
    pub name: &'a str,
    pub owner: &'a str,
    pub generation: &'a str,
}

#[derive(Serialize)]
struct Execution {
    #[serde(flatten)]
    fields: Value,
    // These fields replace the selected build declaration only after
    // rendering. Their order must survive the reference CLI's comparison.
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pull_policy: Option<&'static str>,
}
#[derive(Serialize)]
struct Document<'a> {
    name: &'a str,
    services: BTreeMap<&'a str, Execution>,
    volumes: Value,
    networks: Networks<'a>,
    #[serde(
        rename = "x-hack-native-build",
        skip_serializing_if = "Option::is_none"
    )]
    builds: Option<Declarations>,
    #[serde(
        rename = "x-hack-native-down-hooks",
        skip_serializing_if = "Option::is_none"
    )]
    down: Option<Value>,
    #[serde(
        rename = "x-hack-native-routing",
        skip_serializing_if = "Option::is_none"
    )]
    routing: Option<&'a Value>,
}

// The reference CLI compares the serialized document after removing
// the verified receipt. Keep owned networks first and append ingress.
#[derive(Serialize)]
struct Networks<'a> {
    #[serde(flatten)]
    owned: BTreeMap<String, Network<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ingress: Option<Ingress>,
}
#[derive(Serialize)]
struct Ingress {
    name: &'static str,
    external: bool,
}
#[derive(Serialize)]
struct Network<'a> {
    name: String,
    labels: Labels<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    driver: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    internal: Option<bool>,
}
#[derive(Serialize, Clone, Copy)]
struct Labels<'a> {
    #[serde(rename = "io.hack.native-config.version")]
    version: &'static str,
    #[serde(rename = "io.hack.native-config.instance")]
    instance: &'a str,
    #[serde(rename = "io.hack.native-config.owner")]
    owner: &'a str,
}

type Bridges = BTreeMap<String, (String, Option<bool>)>;
pub(super) fn selected_bridges(graph: &GraphPlan, project: &str) -> Option<Bridges> {
    let p = &graph.plan;
    let mut used = BTreeSet::new();
    for name in graph.environment().workloads.keys() {
        let workload = p.services.get(name).or_else(|| p.jobs.get(name))?;
        if let Some(attachments) = &workload.networks {
            used.extend(attachments.keys().cloned());
        } else {
            used.insert("default".into());
        }
    }
    used.into_iter()
        .map(|key| {
            let internal = if key == "default" {
                None
            } else {
                Some(p.networks.as_ref()?.get(&key)?.internal)
            };
            let name = network::physical(project, &key);
            Some((key, (name, internal)))
        })
        .collect()
}

pub(super) fn custom_network(graph: &GraphPlan, name: &str) -> bool {
    let p = &graph.plan;
    p.services
        .get(name)
        .or_else(|| p.jobs.get(name))
        .and_then(|w| w.networks.as_ref())
        .is_some_and(|networks| networks.keys().any(|name| name != "default"))
}

pub(super) fn eligible(graph: &GraphPlan, root: &Path) -> bool {
    (graph.plan.routes.is_none() || graph.compose_routing.is_some())
        && supported_workloads(graph, root)
}

pub(super) fn supported_workloads(graph: &GraphPlan, root: &Path) -> bool {
    let p = &graph.plan;
    let workloads = p.services.values().chain(p.jobs.values());
    p.storage.is_empty()
        && p.configs.is_empty()
        && p.secrets.is_empty()
        && workloads.into_iter().all(|w| {
            (match (&w.image, &w.build) {
                (Some(_), None) => true,
                (None, Some(_)) => build::paths(root, w).is_some(),
                _ => false,
            }) && source::render(root, &w.mounts).is_some()
                && w.depends_on.iter().all(|d| match d {
                    Dependency::Service { service, condition } => {
                        p.services.get(service).is_some_and(|s| {
                            matches!(condition, ServiceCondition::Started) || s.readiness.is_some()
                        })
                    }
                    Dependency::Job { job, .. } => p.jobs.contains_key(job),
                })
        })
}

pub(crate) struct Refusal {
    code: &'static str,
    kind: &'static str,
    name: String,
}
impl Refusal {
    pub(crate) fn describe(&self) -> (String, Value) {
        let Self { code, kind, name } = self;
        let pointer = format!("/{kind}s/{name}");
        (
            format!(
                "Native Compose does not yet support what {kind} {name} sets ({code} at {pointer}); no engine operation ran. Values omitted."
            ),
            json!({"native_compose_render_refusal":{"code":code,"workload":name,"workload_kind":kind,"pointer":pointer}}),
        )
    }
}

pub(super) fn refusal(graph: &GraphPlan) -> Option<Refusal> {
    for (name, bindings) in &graph.environment().workloads {
        let (workload, kind) = match graph.plan.services.get(name) {
            Some(service) => (service, "service"),
            None => (graph.plan.jobs.get(name)?, "job"),
        };
        let problem = |code| {
            Some(Refusal {
                code,
                kind,
                name: name.clone(),
            })
        };
        // Compose drops an image's CMD when an entrypoint is set. We
        // cannot supply the image's command without first resolving it.
        if workload.entrypoint.is_some() && workload.command.is_none() {
            return problem("E_COMPOSE_IMAGE_COMMAND_OWNER");
        }
        for binding in bindings.values() {
            if matches!(binding, EnvironmentBinding::Endpoint { .. })
                && let Err(code) =
                    super::super::endpoint::url(binding, super::super::endpoint::Consumer::Service)
            {
                return problem(code);
            }
        }
    }
    None
}

fn command(c: &Command) -> Vec<String> {
    match c {
        Command::Exec { exec } => exec.clone(),
        Command::Shell { shell } => vec!["/bin/sh".into(), "-c".into(), shell.clone()],
    }
}

fn process(w: &Workload, obj: &mut Value) {
    if let Some(cmd) = &w.command {
        obj["command"] = json!(command(cmd));
    }
    if let Some(ep) = &w.entrypoint {
        obj["entrypoint"] = match ep {
            Entrypoint::Exec { exec } => json!(exec),
            Entrypoint::Shell { shell } => {
                json!(["/bin/sh", "-c", shell, "hack-native-entrypoint"])
            }
        };
    }
    if let Some(init) = w.init {
        obj["init"] = init.into();
    } else if matches!(w.command, Some(Command::Shell { .. }))
        || matches!(w.entrypoint, Some(Entrypoint::Shell { .. }))
    {
        obj["init"] = true.into();
    }
    if let Some(stop) = &w.shutdown {
        if let Some(signal) = &stop.signal {
            obj["stop_signal"] = json!(signal);
        }
        if let Some(grace) = &stop.grace {
            obj["stop_grace_period"] = json!(grace);
        }
    }
    if let Some(policy) = &w.restart {
        obj["restart"] = match policy {
            Restart::OnFailure {
                max_retries: Some(n),
            } => format!("on-failure:{n}").into(),
            _ => json!(policy)["kind"].clone(),
        };
    }
    if let Some(dir) = &w.working_directory {
        obj["working_dir"] = json!(dir);
    }
    if !w.profiles.is_empty() {
        obj["profiles"] = json!(w.profiles);
    }
    if let Some(policy) = &w.pull_policy {
        obj["pull_policy"] = json!(policy);
    }
    if let Some(Readiness::Exec {
        command: cmd,
        interval,
        timeout,
        retries,
    }) = &w.readiness
    {
        let mut test = vec!["CMD".to_owned()];
        test.extend(command(cmd));
        obj["healthcheck"] =
            json!({"test":test,"interval":interval,"timeout":timeout,"retries":retries});
    }
    for d in &w.depends_on {
        let condition = match d {
            Dependency::Job { .. } => "service_completed_successfully",
            Dependency::Service {
                condition: ServiceCondition::Started,
                ..
            } => "service_started",
            Dependency::Service {
                condition: ServiceCondition::Ready,
                ..
            } => "service_healthy",
        };
        obj["depends_on"][d.name()] = json!({"condition":condition});
    }
}

pub(in crate::compose::authored) fn binding(
    b: &EnvironmentBinding,
    managed: &BTreeMap<String, String>,
) -> Option<String> {
    Some(match b {
        EnvironmentBinding::Managed { key, .. } => managed.get(key)?.clone(),
        EnvironmentBinding::Literal { value }
        | EnvironmentBinding::Default { value }
        | EnvironmentBinding::Runtime { value } => value.clone(),
        EnvironmentBinding::Endpoint { .. } => {
            super::super::endpoint::url(b, super::super::endpoint::Consumer::Service).ok()?
        }
    })
}
fn escape(value: &mut Value) {
    match value {
        Value::String(s) => *s = s.replace('$', "$$"),
        Value::Object(row) => row.values_mut().for_each(escape),
        Value::Array(array) => array.iter_mut().for_each(escape),
        _ => {}
    }
}

/// Down hooks belong to a generation. An existing document without a
/// binding never acquires newly authored commands.
pub(in crate::compose::authored) fn down_binding(
    graph: &GraphPlan,
    explicit: Option<&Option<String>>,
) -> Option<Value> {
    let host = graph.plan.host.as_ref()?;
    if host.down.before.is_empty() && host.down.after.is_empty() {
        return None;
    }
    let mut value = json!({"version":1,"profiles":graph.plan.selected_profiles,
        "inputRevision":graph.compose_revision,"overlay":graph.environment().overlay});
    if let Some(selection) = explicit {
        value["explicitOverlay"] = json!(selection);
    }
    Some(value)
}

impl Render<'_> {
    pub fn document(&self, receipt: Option<&Value>) -> Option<Vec<u8>> {
        let p = &self.plan.plan;
        let values = self.plan.values()?;
        let labels = Labels {
            version: "1",
            instance: self.name,
            owner: self.owner,
        };
        let mut services = BTreeMap::new();
        let mut workloads = BTreeMap::new();
        for (name, vars) in &self.plan.environment().workloads {
            let (kind, w) = if let Some(w) = p.services.get(name) {
                ("service", w)
            } else {
                ("job", p.jobs.get(name)?)
            };
            let managed = values.get(name)?;
            let mut env = BTreeMap::new();
            for (dest, b) in vars {
                let value = binding(b, managed)?;
                if value.contains('\0') {
                    return None;
                }
                env.insert(dest, value);
            }
            let mut obj = json!({"environment":env,"labels":labels});
            obj["labels"]["io.hack.native-config.generation"] = json!(self.generation);
            obj["labels"]["io.hack.native-config.workload"] = json!(kind);
            process(w, &mut obj);
            if let Some(attachments) = &w.networks {
                let mut selected = attachments.clone();
                for attachment in selected.values_mut() {
                    attachment.aliases.sort();
                }
                obj["networks"] = json!(selected);
            }
            if !w.mounts.is_empty() {
                obj["volumes"] = Value::Array(source::render(self.root, &w.mounts)?);
            }
            let (image, pull_policy) = if w.build.is_some() {
                workloads.insert(name.clone(), Declaration::render(self.root, w)?);
                // A declared policy keeps its position in the sorted fields.
                let policy = if w.pull_policy.is_some() {
                    obj["pull_policy"] = "never".into();
                    None
                } else {
                    Some("never")
                };
                (Some(build::tag(self.name, name)), policy)
            } else {
                obj["image"] = json!(w.image.as_ref()?);
                (None, None)
            };
            escape(&mut obj);
            services.insert(
                name.as_str(),
                Execution {
                    fields: obj,
                    image,
                    pull_policy,
                },
            );
        }
        let mut networks = BTreeMap::new();
        for (key, (name, internal)) in selected_bridges(self.plan, self.name)? {
            networks.insert(
                key,
                Network {
                    name,
                    labels,
                    driver: internal.map(|_| "bridge"),
                    internal,
                },
            );
        }
        let ingress = if p.routes.is_some() {
            if networks.contains_key("ingress") {
                return None;
            }
            let planned = routing::planned(self.plan.compose_routing.as_deref()?)?;
            let mut groups = BTreeMap::<&str, Vec<&routing::Site>>::new();
            for site in &planned {
                groups.entry(&site.service).or_default().push(site);
            }
            for (service, sites) in groups {
                routing::attach(&mut services.get_mut(service)?.fields, &sites)?;
            }
            Some(Ingress {
                name: routing::INGRESS,
                external: true,
            })
        } else {
            None
        };
        let doc = Document {
            name: self.name,
            services,
            volumes: json!({}),
            down: down_binding(self.plan, self.explicit_overlay.as_ref()),
            builds: (!workloads.is_empty()).then_some(Declarations {
                version: 1,
                workloads,
            }),
            networks: Networks {
                owned: networks,
                ingress,
            },
            routing: receipt,
        };
        serde_json::to_vec(&doc).ok()
    }
}
