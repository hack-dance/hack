//! Resolve selected build inputs from the current compiler result. A
//! candidate tag belongs to the project only if its full image ID and
//! every projected ownership label agree across independent observations.
use super::{Engine, Error, GraphPlan, Invocation, Result, stop};
use crate::{
    compose::client::PROTOCOL,
    process::Task,
    saved::compose::build::{paths, tag},
};
use hack_config_compiler::{acquisition::PullPolicy, model::Workload};
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Image {
    id: String,
    instance: String,
    owner: String,
    service: String,
    kind: String,
    version: String,
}

struct Intent<'a> {
    service: &'a str,
    kind: &'static str,
    work: &'a Workload,
    tag: String,
}

fn probe(engine: &Engine, args: &[&str], deadline: Option<Instant>) -> Result<Vec<u8>> {
    let mut command = engine.command(args)?;
    let mut limit = Duration::from_secs(15);
    if let Some(end) = deadline {
        limit = limit.min(
            end.checked_duration_since(Instant::now())
                .ok_or(Error::Uncertain)?,
        );
    }
    let output =
        Task::capture_bounded(&mut command, &[], engine.client.signal, limit, 16384, 16384)
            .map_err(|_| Error::Uncertain)?;
    engine.check()?;
    if !output.status.success() {
        return Err(Error::Uncertain);
    }
    Ok(output.stdout)
}

impl Intent<'_> {
    fn observe(&self, engine: &Engine, deadline: Option<Instant>) -> Result<Option<String>> {
        let data = probe(
            engine,
            &[
                "image",
                "ls",
                "--no-trunc",
                "--filter",
                &format!("reference={}", self.tag),
                "--format",
                "{{.ID}}",
            ],
            deadline,
        )?;
        let id = std::str::from_utf8(&data)
            .map_err(|_| Error::Uncertain)?
            .trim();
        if id.is_empty() {
            return Ok(None);
        }
        if id.len() != 71
            || !id.strip_prefix("sha256:").is_some_and(|hex| {
                hex.bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            })
        {
            return Err(Error::Uncertain);
        }
        let raw = probe(
            engine,
            &[
                "image",
                "inspect",
                &self.tag,
                "--format",
                &PROTOCOL.authored_image,
            ],
            deadline,
        )?;
        let image: Image = serde_json::from_slice(&raw).map_err(|_| Error::Uncertain)?;
        let g = engine.generation;
        if image.id != id
            || image.version != "1"
            || image.instance != g.name
            || image.owner != g.owner
            || image.kind != self.kind
            || image.service != self.service
        {
            return Err(Error::Uncertain);
        }
        Ok(Some(image.id))
    }

    fn execute(&self, engine: &Engine, deadline: Option<Instant>, json: bool) -> Result<()> {
        let g = engine.generation;
        let (context, dockerfile) = paths(&g.root, self.work).ok_or(Error::Uncertain)?;
        let mut child = engine
            .client
            .helper(&["buildx", "build", "--load", "--tag", &self.tag, "--file"]);
        child.arg(std::path::Path::new(&context).join(dockerfile));
        if let Some(target) = self.work.build.as_ref().and_then(|b| b.target.as_deref()) {
            child.args(["--target", target]);
        }
        for (key, value) in [
            ("io.hack.native-config.version", "1"),
            ("io.hack.native-config.instance", &g.name),
            ("io.hack.native-config.owner", &g.owner),
            ("io.hack.native-config.workload", self.kind),
            ("com.docker.compose.project", &g.name),
            ("com.docker.compose.service", self.service),
        ] {
            child.arg("--label").arg(format!("{key}={value}"));
        }
        child.arg(context);
        let mut child = engine.isolate(&child)?;
        if !stop::execute(&mut child, json, deadline, engine.client.signal).unwrap_or(false) {
            return Err(Error::Startup);
        }
        Ok(())
    }
}

fn selected<'a>(
    graph: &'a GraphPlan,
    cmd: &'a Invocation,
    project: &str,
    include_dependencies: bool,
) -> Result<Vec<Intent<'a>>> {
    let mut pending: Vec<_> =
        if let Some(name) = cmd.value("@service").filter(|_| cmd.path == "run") {
            vec![name]
        } else {
            graph
                .environment()
                .workloads
                .keys()
                .map(String::as_str)
                .collect()
        };
    let mut seen = BTreeSet::new();
    let mut intents = Vec::new();
    while let Some(service) = pending.pop() {
        if !seen.insert(service) {
            continue;
        }
        let (kind, work) = if let Some(w) = graph.plan.services.get(service) {
            ("service", w)
        } else {
            ("job", graph.plan.jobs.get(service).ok_or(Error::Service)?)
        };
        if !graph.environment().workloads.contains_key(service) {
            return Err(Error::Service);
        }
        if include_dependencies {
            pending.extend(work.depends_on.iter().map(|d| d.name()));
        }
        if work.build.is_some() {
            intents.push(Intent {
                service,
                kind,
                work,
                tag: tag(project, service),
            });
        }
    }
    intents.sort_unstable_by_key(|intent| intent.service);
    Ok(intents)
}

pub(super) fn failure(error: Error) -> Error {
    let reason = match error {
        Error::Startup => return error,
        Error::Changed => "engine-changed",
        Error::Ownership => "resource-ownership",
        Error::ProbeTimeout | Error::Timeout => "probe-timeout",
        Error::Budget => "probe-budget",
        _ => "unclassified",
    };
    Error::StartUncertain("workload-execution", reason)
}

pub(super) fn prepare(
    graph: &GraphPlan,
    cmd: &Invocation,
    engine: &mut Engine,
    budget: Option<Duration>,
    mut guard: impl FnMut(&mut Engine, Option<Instant>) -> Result<()>,
) -> Result<()> {
    // The private routed projection runs with --no-deps. Building the
    // dependency tree here could overwrite images of the running stack.
    let intents = selected(
        graph,
        cmd,
        &engine.generation.name,
        engine.generation.projection_id.is_none(),
    )?;
    if intents.is_empty() {
        return Ok(());
    }
    let deadline = budget.map(|ms| Instant::now() + ms);
    let mut fresh = |e: &mut Engine| -> Result<()> {
        guard(e, deadline)?;
        let until = Instant::now() + Duration::from_secs(15);
        e.confirm_until(deadline.map_or(until, |d| d.min(until)))?;
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(Error::Uncertain);
        }
        Ok(())
    };
    fresh(engine)?;
    let cached = intents
        .iter()
        .map(|i| i.observe(engine, deadline))
        .collect::<Result<Vec<_>>>()?;
    let mut admitted = Vec::new();
    for (intent, old) in intents.iter().zip(cached) {
        if intent.observe(engine, deadline)? != old {
            return Err(Error::Uncertain);
        }
        if old.is_none() || matches!(intent.work.pull_policy, Some(PullPolicy::Build)) {
            fresh(engine)?;
            intent.execute(engine, deadline, cmd.flag("json"))?;
        }
        let id = intent.observe(engine, deadline)?.ok_or(Error::Uncertain)?;
        admitted.push((intent, id));
    }
    for (intent, id) in admitted {
        if intent.observe(engine, deadline)?.as_ref() != Some(&id) {
            return Err(Error::Uncertain);
        }
    }
    fresh(engine)
}
