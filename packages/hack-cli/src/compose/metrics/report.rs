//! Bind both short and full Docker stats IDs to the observed Compose
//! inventory. Recheck start times after sampling before attributing a rate.
use super::{
    Engine, inventory, resource,
    stats::{Group, Sample},
};
use crate::output;
use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy)]
struct Member<'a> {
    project: &'a str,
    service: &'a str,
    container: &'a inventory::Container,
}
impl Member<'_> {
    fn started(&self) -> Option<&str> {
        let state = &self.container.detail["State"];
        if state["Status"] != "running" {
            return None;
        }
        let health = &state["Health"];
        if !health.is_null()
            && !matches!(
                health["Status"].as_str(),
                Some("healthy" | "starting" | "unhealthy")
            )
        {
            return None;
        }
        let value = state["StartedAt"].as_str()?;
        if value.starts_with("0001-") {
            return None;
        }
        time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339).ok()?;
        Some(value)
    }

    fn detail(&self, sample: &Sample, starts: &HashMap<String, String>) -> Value {
        let container = self.container;
        let mut row = sample.detail();
        row["project"] = json!(self.project);
        row["service"] = json!(self.service);
        row["name"] = json!(container.base["Names"].as_str().unwrap_or_default());
        row["mounts"] = json!(inventory::mounts(&container.detail));
        row["configuredMemoryLimitBytes"] = json!(
            container.detail["Memory"]
                .as_u64()
                .filter(|n| *n <= 9_007_199_254_740_991)
        );
        row["startedAt"] = json!(
            self.started()
                .filter(|start| starts.get(&container.id).is_some_and(|seen| seen == start))
        );
        row
    }
}

#[derive(Default)]
pub(super) struct Report {
    pub projects: Vec<Value>,
    pub services: Vec<Value>,
    pub total: Value,
    pub containers: Vec<Value>,
    pub sampled: Option<u64>,
}

fn confirmed(engine: &Engine<'_>, ids: IndexSet<&str>) -> HashMap<String, String> {
    let mut result = HashMap::new();
    if ids.is_empty() {
        return result;
    }
    let mut args = vec![
        "inspect",
        "--type",
        "container",
        "--format",
        r#"{"id":{{json .Id}},"startedAt":{{json .State.StartedAt}}}"#,
    ];
    args.extend(ids.iter().copied());
    if let Some(raw) = engine.read(&args) {
        for row in raw
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        {
            if let (Some(id), Some(time)) = (
                row["id"].as_str(),
                row["startedAt"].as_str().filter(|s| !s.is_empty()),
            ) {
                for key in [id, id.get(..12).unwrap_or_default()] {
                    if ids.contains(key) {
                        result.insert(key.to_owned(), time.to_owned());
                    }
                }
            }
        }
    }
    result
}

pub(super) fn matches(project: &str, filter: Option<&str>) -> bool {
    filter.is_none_or(|name| {
        project == name
            || project
                .strip_prefix(name)
                .is_some_and(|suffix| suffix.starts_with("--"))
    })
}

pub(super) fn sample(
    engine: &Engine<'_>,
    projects: &inventory::Projects,
    filter: Option<&str>,
    details: bool,
) -> Result<Report, String> {
    let mut args = vec!["stats", "--no-stream", "--format", "{{json .}}"];
    let mut members = HashMap::new();
    let mut ids = IndexSet::new();
    for (project, services) in projects {
        if !matches(project, filter) {
            continue;
        }
        for (service, containers) in services {
            for container in containers {
                let id = container.id.as_str();
                if !resource::name(id)
                    || container.base["State"] != "running"
                    || container.labels["hack.lifecycle.process"] == "true"
                {
                    continue;
                }
                ids.insert(id);
                let member = Member {
                    project,
                    service,
                    container,
                };
                members.insert(id, member);
                if let Some(short) = id.get(..12) {
                    members.insert(short, member);
                }
            }
        }
    }
    if ids.is_empty() {
        return Ok(Report::default());
    }
    args.extend(ids);
    let stats = engine.query(&args)?;
    let sampled = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok());
    let samples = stats.lines().filter_map(Sample::parse).collect::<Vec<_>>();
    if samples.is_empty() {
        return Err("docker stats returned no samples".into());
    }
    let mut by_project = HashMap::<&str, Group>::new();
    let mut by_service = IndexMap::<(&str, &str), Group>::new();
    let mut total = Group::default();
    let mut details_for = Vec::new();
    let mut verify = IndexSet::new();
    for row in &samples {
        total.add(row);
        let Some(member) = row.id.as_deref().and_then(|k| members.get(k)) else {
            continue;
        };
        by_project.entry(member.project).or_default().add(row);
        by_service
            .entry((member.project, member.service))
            .or_default()
            .add(row);
        if details {
            details_for.push((member, row));
            if member.started().is_some() {
                verify.insert(member.container.id.as_str());
            }
        }
    }
    by_service.sort_by(|(p, s), _, (other, service), _| {
        output::locale_cmp(p, other).then_with(|| output::locale_cmp(s, service))
    });
    let starts = confirmed(engine, verify);
    Ok(Report {
        projects: projects
            .keys()
            .filter_map(|name| by_project.get(name.as_str()).map(|g| g.project(name)))
            .collect(),
        services: by_service
            .into_iter()
            .map(|((project, name), g)| g.service(project, name))
            .collect(),
        containers: details_for
            .into_iter()
            .map(|(m, s)| m.detail(s, &starts))
            .collect(),
        total: total.project("total"),
        sampled,
    })
}
