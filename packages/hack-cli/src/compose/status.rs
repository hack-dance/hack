//! A single read of Compose's JSON output backs both the dashboard and
//! ordinary status. Admission ends before starting docker. Never re-run a
//! malformed or unsuccessful listing in the compatibility executable.
mod architecture;
mod display;
pub(crate) use display::retained as retained_table;
pub(crate) mod environment;
mod error;
use super::{Compose, Instance, docker, remotes};
use crate::{
    cli::Invocation,
    config::{self, Engine},
    output::{self, Item},
    process::QuitSignals,
    project::Project,
    settings,
};
pub(crate) use display::plain as plain_line;
use environment::{Observation, Report};
use error::Error;
pub(super) fn engine_failure(
    response: &docker::Response,
    values: &[&str],
) -> (&'static str, String) {
    Error::with_values(response, values).parts()
}
use indexmap::{IndexMap, IndexSet};
use serde::Serialize;
use serde_yaml_ng::Value as Yaml;
use std::{
    collections::HashSet,
    io,
    process::ExitCode,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

pub(super) type Row = IndexMap<String, Item>;
type Waiting = IndexMap<String, Vec<String>>;

pub(super) fn field<'a>(row: &'a Row, name: &str) -> Option<&'a str> {
    match row.get(name)? {
        Item::Text(text) => Some(text),
        _ => None,
    }
}

/// New Compose prints one object per line. Older versions use an array.
/// An empty result is valid. Never silently drop one bad row.
pub(super) fn parse(stdout: &str) -> Option<Vec<Row>> {
    let mut rows = Vec::new();
    for line in stdout
        .split('\n')
        .map(settings::trim)
        .filter(|s| !s.is_empty())
    {
        let mut item: Item = serde_json::from_str(line).ok()?;
        // Preserve non-integral Docker metadata, even when it lies outside
        // the exact-integer subset the config reader can display.
        item.order_keys();
        match item {
            Item::Object(row) => rows.push(row),
            Item::List(list) => {
                for entry in list {
                    let Item::Object(row) = entry else {
                        return None;
                    };
                    rows.push(row);
                }
            }
            _ => return None,
        }
    }
    Some(rows)
}

/// A waiting service must itself be present, so profile filtering cannot
/// remove it. Keep external definitions and interpolated conditions with
/// the full Compose graph resolver.
fn dependencies(file: &Yaml, json: bool) -> Option<Waiting> {
    if file.get("include").is_some() {
        return None;
    }
    let mut graph = Waiting::new();
    let Some(services) = file.get("services").filter(|v| !v.is_null()) else {
        return Some(graph);
    };
    for (name, service) in services.as_mapping()? {
        let name = name.as_str()?;
        if service.get("extends").is_some() || (!json && service.get("labels").is_some()) {
            return None;
        }
        let Some(deps) = service.get("depends_on").and_then(Yaml::as_mapping) else {
            continue;
        };
        for (dependency, spec) in deps {
            let Some(condition) = spec.get("condition").and_then(Yaml::as_str) else {
                continue;
            };
            if condition.contains('$') {
                return None;
            }
            if condition == "service_completed_successfully" {
                graph
                    .entry(name.to_owned())
                    .or_default()
                    .push(dependency.as_str()?.to_owned());
            }
        }
    }
    Some(graph)
}

fn waiting(items: &[Row], graph: &Waiting) -> Waiting {
    let services = |state: &'static str| {
        items
            .iter()
            .filter(move |row| field(row, "State").is_some_and(|s| s.eq_ignore_ascii_case(state)))
            .filter_map(|row| field(row, "Service"))
            .filter(|s| !s.is_empty())
    };
    let running: HashSet<_> = services("running").collect();
    let mut waiting = Waiting::new();
    for service in services("created") {
        if let Some(deps) = graph.get(service) {
            let blockers: Vec<_> = deps
                .iter()
                .filter(|s| running.contains(s.as_str()))
                .cloned()
                .collect();
            if !blockers.is_empty() {
                waiting.insert(service.to_owned(), blockers);
            }
        }
    }
    waiting
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    project: String,
    branch: Option<String>,
    compose_project: String,
    items: Vec<Row>,
    waiting: Waiting,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    remotes: Vec<remotes::Report>,
    #[serde(skip_serializing_if = "Option::is_none")]
    env: Option<Report>,
}

struct Selection {
    project: Project,
    name: String,
    instance: Instance,
    profiles: IndexSet<String>,
    graph: Waiting,
    env: Option<Observation>,
    remotes: remotes::Observed,
}

impl Selection {
    fn select(cmd: &Invocation, signal: &AtomicUsize) -> Option<Self> {
        let project = Project::select(cmd).ok()?;
        let start = super::target::start(cmd, &project);
        let (compose, file) = Compose::parse(&project, start)?;
        if config::selected_engine(Some((&compose.settings, &project.root)))? != Engine::Compose {
            return None;
        }
        let graph = dependencies(&file, cmd.flag("json"))?;
        let instance = Instance::select(cmd, &project, &compose.settings, signal)?;
        let profiles = cmd
            .value("profile")
            .unwrap_or_default()
            .split(',')
            .map(settings::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        // ps always looks up the exact label used by this listing. A
        // newer saved launch under another base is a different instance.
        let label = instance.name(&compose.name);
        let remotes = remotes::Observed::prepare(
            &project.dir,
            &compose.settings,
            instance.branch.as_ref().map(|_| label.as_str()),
        )?;
        let env = Observation::select(&project, &compose, &label, cmd, signal)?;
        let (again, yaml) = Compose::parse(&project, start)?;
        if !project.unchanged()
            || again != compose
            || yaml != file
            || config::selected_engine(Some((&compose.settings, &project.root)))? != Engine::Compose
        {
            return None;
        }
        Some(Self {
            project,
            remotes,
            name: compose.name,
            instance,
            profiles,
            graph,
            env,
        })
    }

    fn read(&self, signal: &AtomicUsize, request: &Invocation) -> Result<Status, Error> {
        let mut cmd = docker::command();
        cmd.arg("compose").current_dir(&self.project.dir);
        let compose_project = self.instance.name(&self.name);
        self.instance.notice();
        if self.instance.branch.is_some() {
            cmd.arg("-p").arg(&compose_project);
        }
        cmd.arg("--project-directory")
            .arg(&self.project.dir)
            .arg("-f")
            .arg(self.project.dir.join("docker-compose.yml"));
        for profile in &self.profiles {
            cmd.arg("--profile").arg(profile);
        }
        cmd.args(["ps", "--all", "--format", "json"]);
        let response = docker::read(&mut cmd, signal, Instant::now() + Duration::from_secs(15))
            .map_err(Error::from_io)?;
        if response.code != 0 {
            return Err(Error::classify(&response));
        }
        let mut items = parse(&response.stdout).ok_or_else(Error::invalid)?;
        let waiting = waiting(&items, &self.graph);
        // Freshness is advisory. Once the Docker read ran, never replay
        // it or recommend an action against a changed launch or checkout.
        let env = self.env.as_ref().and_then(|before| {
            if !items.iter().any(|row| environment::running(row).is_some()) {
                return None;
            }
            let current = Self::select(request, signal)?;
            if self.project != current.project
                || self.instance != current.instance
                || self.name != current.name
            {
                return None;
            }
            before.report(
                request,
                self.instance.branch.as_deref(),
                &items,
                current.env.as_ref()?,
            )
        });
        if request.flag("json") {
            architecture::annotate(&mut items, signal);
        }
        let remotes = self.remotes.read(&items, &Default::default());
        Ok(Status {
            remotes,
            project: self.name.clone(),
            branch: self.instance.branch.clone(),
            compose_project,
            items,
            waiting,
            env,
        })
    }
}

/// Explain a foreground exec's exit 1 without running it again. Share
/// the status parser and redact values only the Compose child saw.
pub(super) fn inspect_rows(
    cmd: &mut std::process::Command,
    signal: &AtomicUsize,
    managed: &std::collections::BTreeMap<String, String>,
) -> Result<Vec<Row>, (&'static str, String)> {
    let mut command = crate::host::Program::prepare(cmd)
        .ok_or_else(|| Error::from_io(io::ErrorKind::NotFound.into()).parts())?
        .into_command();
    let reply = docker::read(
        &mut command,
        signal,
        Instant::now() + Duration::from_secs(15),
    )
    .map_err(|e| Error::from_io(e).parts())?;
    if reply.code != 0 {
        let redact = managed
            .iter()
            .filter(|(k, v)| std::env::var(k).ok().as_ref() != Some(v))
            .map(|(_, v)| v.as_str())
            .collect::<Vec<_>>();
        return Err(Error::with_values(&reply, &redact).parts());
    }
    parse(&reply.stdout).ok_or_else(|| Error::invalid().parts())
}

pub(super) fn running(
    cmd: &mut std::process::Command,
    service: &str,
    signal: &AtomicUsize,
    managed: &std::collections::BTreeMap<String, String>,
) -> Result<bool, (&'static str, String)> {
    let rows = inspect_rows(cmd, signal, managed)?;
    Ok(rows.iter().any(|row| {
        field(row, "Service").map(settings::trim) == Some(service)
            && field(row, "State")
                .is_some_and(|s| settings::trim(s).eq_ignore_ascii_case("running"))
    }))
}

pub fn ps(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "path",
        "project",
        "branch",
        "profile",
        "wide",
        "json",
        "no-interactive",
    ]) || settings::var("HACK_AUTOSTART_LOGIN")? == "1"
        || (cmd.value("project").is_some() && settings::pending_candidate())
    {
        return None;
    }
    let json = cmd.flag("json");
    let color = !json && settings::color()?;
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let interrupted = || {
        let sig = signal.load(Ordering::Relaxed);
        (sig != 0).then(|| Ok(ExitCode::from(128 + sig as u8)))
    };
    let selection = Selection::select(cmd, signal);
    if let Some(code) = interrupted() {
        return Some(code);
    }
    let response = selection?.read(signal, cmd);
    if let Some(code) = interrupted() {
        return Some(code);
    }
    Some(match response {
        Err(error) => error.show(json),
        Ok(status) if json => output::stream::json(&status, signal),
        Ok(status) => output::stream::write(signal, |out| {
            display::table(out, &status, cmd.flag("wide"), color)
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_invalid_row_invalidates_the_whole_listing() {
        for s in [
            "{}\nnull",
            "[{},9]",
            "[[]]",
            "{}\n[]\n{",
            "true",
            "\"text\"",
        ] {
            assert!(parse(s).is_none());
        }
        assert_eq!(parse(" \n{}\r\n[{},{}]\n\n").unwrap().len(), 3);
    }
}
