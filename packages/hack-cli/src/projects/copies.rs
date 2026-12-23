//! One read-only "ps --copies" report. Decide the backend once. An
//! unavailable owner affects its row, never which backend we query next.
mod inventory;
mod native;
pub(super) mod select;

use crate::{
    cli::Invocation,
    compose,
    config::{self, Engine},
    inputs, output,
    process::{QuitSignals, interrupted_exit},
    project::{self, Project},
    saved, settings,
};
use indexmap::{IndexMap, IndexSet};
use serde::Serialize;
use serde_json::Value;
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicUsize,
};

#[derive(Serialize)]
struct Checkout {
    root: PathBuf,
    #[serde(rename = "projectDir")]
    dir: PathBuf,
    kind: &'static str,
    name: String,
    #[serde(skip)]
    branch: Option<String>,
}
impl Checkout {
    fn primary(&self) -> bool {
        self.kind == "primary"
    }
}

#[derive(Serialize)]
struct CopyRow<'a> {
    branch: Option<String>,
    checkout: &'a Checkout,
    instance: Option<String>,
    backend: &'static str,
    state: String,
    address: Option<String>,
    authored: bool,
    #[serde(skip)]
    recovery: Option<String>,
}

#[derive(Default, Clone)]
struct Observation {
    services: IndexMap<String, String>,
    recovery: Option<String>,
}
fn rank(state: &str) -> u8 {
    match state {
        s if s.starts_with("exited (") && s != "exited (0)" => 0,
        "port-down" => 1,
        "unhealthy" => 2,
        "restarting" => 3,
        "starting" => 4,
        "running" => 5,
        "healthy" => 6,
        "unknown" => 8,
        _ => 7,
    }
}
fn live(state: &str) -> bool {
    matches!(
        state,
        "running" | "healthy" | "unhealthy" | "starting" | "port-down"
    )
}
impl Observation {
    fn add(&mut self, name: &str, state: String) {
        if self
            .services
            .get(name)
            .is_none_or(|s| rank(&state) < rank(s))
        {
            self.services.insert(name.to_owned(), state);
        }
    }
    fn state(&self) -> &str {
        self.services
            .values()
            .min_by_key(|v| rank(v))
            .map_or("unknown", String::as_str)
    }
}

fn lower_hex(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
fn digest(s: &str) -> bool {
    s.len() == 64 && lower_hex(s)
}
struct Inputs {
    project: Option<Project>,
    config: Value,
    authored: bool,
    base: String,
    sites: super::checkout::Hosts,
    names: IndexMap<String, Option<String>>,
    valid: bool,
}
impl Inputs {
    fn read(root: &Path, dir: &Path) -> Self {
        let project = Project::exact(root, dir);
        let kind = inputs::format_at(root, false);
        let authored = kind == Some(inputs::Format::Native);
        let filename = if authored {
            "hack.project.json"
        } else {
            "hack.config.json"
        };
        let config = match inputs::document(&dir.join(filename)) {
            Some(Some(text)) => hack_config_compiler::read_document(text.as_bytes())
                .ok()
                .filter(Value::is_object),
            Some(None) if !authored => Some(serde_json::json!({})),
            _ => None,
        };
        let valid = project.as_ref().is_some_and(Project::unchanged)
            && matches!(kind, Some(inputs::Format::Legacy | inputs::Format::Native))
            && config.is_some();
        let config = config.unwrap_or_default();
        let mut base = config["name"]
            .as_str()
            .map(settings::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| project::slug(root.file_name()?.to_str()?))
            .unwrap_or_default();
        let mut sites = IndexMap::new();
        if !authored
            && let Some(Some(text)) = inputs::document(&dir.join("docker-compose.yml"))
            && let Ok(doc) = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&text)
        {
            if let Some(name) = doc
                .get("name")
                .and_then(|s| s.as_str())
                .map(settings::trim)
                .filter(|s| !s.is_empty())
            {
                base = name.to_owned();
            }
            if let Some(services) = doc.get("services").and_then(|s| s.as_mapping()) {
                for (key, body) in services {
                    if let Some(service) = key.as_str() {
                        sites.insert(service.to_owned(), super::checkout::site_labels(body));
                    }
                }
            }
        }
        let names = project
            .as_ref()
            .and_then(compose::branch_metadata)
            .map(|usage| usage.names)
            .unwrap_or_default();
        Self {
            project,
            authored,
            config,
            base,
            sites,
            names,
            valid,
        }
    }
    fn address(
        &self,
        instance: Option<&str>,
        observed: &Observation,
        native: bool,
    ) -> Option<String> {
        if self.authored || !live(observed.state()) {
            return None;
        }
        let rewrite = match instance {
            None => None,
            Some(name) => Some(compose::branch_routes(
                self.project.as_ref()?,
                &self.config,
                name,
            )?),
        };
        let port = if native {
            use crate::native::{
                self,
                https::{self, Https},
            };
            match https::select(
                &self.project.as_ref()?.root,
                Some(&self.base),
                native::selected_home,
            )? {
                Https::Invalid => return None,
                Https::Absent => None,
                Https::Port(port) => Some(port),
            }
        } else {
            None
        };
        for (service, sites) in &self.sites {
            if observed
                .services
                .get(service)
                .is_none_or(|s| !live(s) || s == "port-down")
            {
                continue;
            }
            let url = sites
                .iter()
                .flat_map(|s| s.split(|c: char| c.is_whitespace() || c == ','))
                .find_map(|site| {
                    if site.is_empty() || site.contains(['*', '{', '}', '$']) {
                        return None;
                    }
                    let mut url = if site.contains("://") {
                        url::Url::parse(site)
                    } else {
                        url::Url::parse(&format!("https://{site}"))
                    }
                    .ok()?;
                    if !matches!(url.scheme(), "https" | "http")
                        || !url.username().is_empty()
                        || url.password().is_some()
                    {
                        return None;
                    }
                    if let Some(qualify) = &rewrite {
                        let host = qualify(url.host_str()?)?;
                        url.set_host(Some(&host)).ok()?;
                    }
                    if url.scheme() == "https" && url.port().is_none() && port.is_some() {
                        url.set_port(port).ok()?;
                    }
                    Some(
                        if url.path() == "/" && url.query().is_none() && url.fragment().is_none() {
                            url.origin().ascii_serialization()
                        } else {
                            url.to_string()
                        },
                    )
                });
            if url.is_some() {
                return url;
            }
        }
        None
    }
}

pub(crate) fn list(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    let json = cmd.flag("json");
    if cmd.value("branch").is_some() || cmd.value("profile").is_some() || cmd.flag("wide") {
        return Some(output::usage(
            json,
            "ps",
            "--copies cannot be combined with --branch, --profile or --wide.",
        ));
    }
    if !cmd.only(&[
        "copies",
        "path",
        "project",
        "json",
        "no-interactive",
        "timings",
        "timings-file",
    ]) {
        return None;
    }
    let project = Project::select(cmd).ok()?;
    let config = Inputs::read(&project.root, &project.dir).config;
    let engine = config::selected_engine(Some((&config, &project.root)))?;
    if let Some(message) = project::lifecycle_options(cmd, engine == Engine::Native) {
        return Some(output::usage(json, "ps", message));
    }
    let home = if engine == Engine::Native
        && (cmd.flag("timings") || cmd.value("timings-file").is_some())
    {
        crate::native::selected_home()?
    } else {
        project.root.clone()
    };
    let mut timing = crate::authored::timings::Finite::prepare(cmd, &home)?;
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let selected = select::Selection::read(&project, &config, cmd, signal);
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    let selected = selected?;
    let mut code = None;
    let backend = if engine == Engine::Native {
        "native"
    } else {
        "compose"
    };
    let runtime = if engine == Engine::Native {
        let source = native::Runtime::selected(exe, &project.root, signal);
        if source.is_none() {
            code = Some("E_NATIVE_SETUP_REQUIRED")
        }
        source
    } else {
        None
    };
    let inventory = if engine == Engine::Compose {
        match compose::inventory::copies(signal) {
            Ok(members) => Some(inventory::Inventory::new(members)),
            Err(reason) => {
                code = Some(reason);
                None
            }
        }
    } else {
        None
    };
    let mut rows = Vec::new();
    let mut requests = Vec::new();
    let mut configs = Vec::new();
    for checkout in &selected.checkouts {
        if let Some(exit) = interrupted_exit(signal) {
            return Some(Ok(exit));
        }
        let inputs = Inputs::read(&checkout.root, &checkout.dir);
        let auto = selected.automatic(checkout, &inputs);
        let mut found = inventory
            .as_ref()
            .map(|obs| obs.matches(checkout, &inputs))
            .unwrap_or_default();
        let mut instances = IndexSet::from([auto.clone()]);
        instances.extend(found.keys().cloned());
        instances.extend(native::saved(checkout, inputs.authored));
        for instance in instances {
            let branch = match &instance {
                None => checkout.branch.clone(),
                Some(name) => inputs
                    .names
                    .get(name)
                    .cloned()
                    .flatten()
                    .or_else(|| {
                        if instance == auto {
                            checkout.branch.clone()
                        } else {
                            None
                        }
                    })
                    .or_else(|| Some(name.clone())),
            };
            let observed = if inputs.valid {
                found.swap_remove(&instance).unwrap_or_default()
            } else {
                Observation::default()
            };
            if inputs.valid && runtime.is_some() {
                requests.push((rows.len(), configs.len()));
            }
            rows.push(CopyRow {
                branch,
                checkout,
                backend,
                authored: inputs.authored,
                state: observed.state().to_owned(),
                address: inputs.address(instance.as_deref(), &observed, false),
                instance,
                recovery: None,
            });
        }
        configs.push(inputs)
    }
    if let Some(runtime) = runtime
        && !timing
            .observe(|| Some(runtime.observe(&requests, &configs, &mut rows)))
            .unwrap_or(false)
    {
        code = Some("E_TIMEOUT")
    }
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    Some(timing.finish(Some(signal), false, || {
        render(&selected.name, &rows, backend, code, json)
    }))
}

fn render(
    project: &str,
    rows: &[CopyRow<'_>],
    backend: &str,
    code: Option<&str>,
    json: bool,
) -> io::Result<ExitCode> {
    if json {
        output::result(
            serde_json::json!({"project":project,"copies":rows,"observation":{"ok":code.is_none(),"code":code}}),
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    let mut seen = IndexMap::new();
    let mut counts = IndexMap::new();
    for row in rows {
        *seen.entry((&row.branch, &row.checkout.name)).or_insert(0) += 1;
        *counts.entry(&row.state).or_insert(0) += 1;
    }
    let mut cells = rows
        .iter()
        .map(|row| {
            let name = &row.checkout.name;
            let label = if seen[&(&row.branch, name)] > 1 {
                format!(
                    "{name} ({})",
                    row.instance.as_deref().unwrap_or("default instance")
                )
            } else {
                name.clone()
            };
            vec![
                output::label(row.branch.as_deref().unwrap_or("-")),
                output::label(&label),
                output::label(&row.state),
                output::label(row.address.as_deref().unwrap_or(if row.authored {
                    ""
                } else {
                    "no address"
                })),
            ]
        })
        .collect::<Vec<_>>();
    let mut stdout = io::stdout().lock();
    let mut summary = format!(
        "{} {} on {backend}",
        rows.len(),
        if rows.len() == 1 { "copy" } else { "copies" }
    );
    for (state, count) in counts {
        summary.push_str(&format!(" · {count} {}", output::label(state)));
    }
    cells.insert(
        0,
        vec![
            "BRANCH".into(),
            "CHECKOUT".into(),
            "STATE".into(),
            "ADDRESS".into(),
        ],
    );
    output::table_to(&mut stdout, &cells, &summary)?;
    match code {
        Some("E_NATIVE_SETUP_REQUIRED") => writeln!(
            stdout,
            "native runtime unavailable · install the hack-next candidate https://github.com/hack-dance/hack/blob/main/docs/versions/v5/install.md#turn-on-the-native-engine-preview"
        )?,
        Some(_) => writeln!(stdout, "{backend} status could not be fully observed")?,
        None => {}
    }
    for hint in rows.iter().filter_map(|r| r.recovery.as_ref()) {
        writeln!(stdout, "{}", output::label(hint))?
    }
    stdout.flush()?;
    Ok(ExitCode::SUCCESS)
}
