//! A status read observes the exact Compose label, not the newest launch
//! for that branch. A different launch cannot explain the listed services.
//! Retain only comparison results and source names, never resolved values.
mod sources;
use super::{Row, field};
use crate::{
    cli::Invocation,
    compose::{Compose, freshness::Record, launch},
    config::{self, ExecutionEnv},
    inputs, output,
    project::Project,
    settings,
};
use serde::Serialize;
use sources::Sources;
use std::{
    collections::{BTreeMap, HashSet},
    sync::atomic::AtomicUsize,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Report {
    pub stale: bool,
    pub reason: Option<&'static str>,
    pub stale_services: Vec<String>,
    pub modified_sources: Vec<String>,
    pub apply_command: Option<String>,
    pub env_name: Option<String>,
}

pub(super) struct Observation {
    state: [u8; 32],
    overlay: Option<String>,
    modified: Vec<String>,
    changed: BTreeMap<String, bool>,
}

fn apply(
    path: Option<&str>,
    project: Option<&str>,
    branch: Option<&str>,
    overlay: Option<&str>,
    service: Option<&str>,
    engine: config::Engine,
) -> Option<String> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let launcher = crate::launcher::display_name(&exe)?;
    let mut hint = if engine == config::Engine::Native || launcher == "hack" {
        "hack env apply".to_owned()
    } else {
        format!("HACK_RUNTIME_BACKEND=compose {launcher} env apply")
    };
    for (name, value) in [
        ("path", path),
        ("project", project),
        ("branch", branch),
        ("env", overlay),
        ("service", service),
    ] {
        let Some(value) = value.map(settings::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        hint.push_str(" --");
        hint.push_str(name);
        hint.push(' ');
        hint.push_str(&crate::launcher::quote(value));
    }
    Some(crate::launcher::single_line_command(hint))
}

fn compare(
    project: &Project,
    compose: &Compose,
    overlay: Option<String>,
    record: &Record,
    modern: bool,
    engine: config::Engine,
    signal: &AtomicUsize,
) -> Option<BTreeMap<String, bool>> {
    let exact = Project::exact(&project.root, &project.dir)?;
    let env = ExecutionEnv::for_status(exact, settings::home()?, Some(overlay), signal, engine)?;
    let globals = env.compose_globals(signal)?;
    let mut budget = hack_config_compiler::MAX_INPUT_BYTES;
    let mut services: BTreeMap<String, BTreeMap<String, String>> = compose
        .services
        .iter()
        .map(|s| (s.clone(), BTreeMap::new()))
        .collect();
    let resolved = env.compose_bindings(&globals, |service, key, value, _| {
        budget = budget.checked_sub(key.len() + value.len())?;
        services.get_mut(service)?.insert(key.into(), value.into());
        Some(())
    })?;
    if resolved != modern || env.compose_globals(signal)? != globals {
        return None;
    }
    record.comparisons(&services, &globals, &env)
}

pub(super) fn running(row: &Row) -> Option<&str> {
    field(row, "State")?
        .eq_ignore_ascii_case("running")
        .then_some(())?;
    field(row, "Service")
}

impl Observation {
    pub fn select(
        project: &Project,
        compose: &Compose,
        label: &str,
        cmd: &Invocation,
        signal: &AtomicUsize,
    ) -> Option<Option<Self>> {
        let Some(text) = launch::document(&project.dir)? else {
            return Some(None);
        };
        let value = hack_config_compiler::read_document(text.as_bytes()).ok()?;
        inputs::import_budget(&value)?;
        let Some(row) = value["entries"].as_array()?.iter().find(|row| {
            row["composeProject"].as_str().map(settings::trim) == Some(label)
                && row["updatedAt"]
                    .as_str()
                    .is_some_and(|s| !settings::trim(s).is_empty())
        }) else {
            return Some(None);
        };
        let started = OffsetDateTime::parse(settings::trim(row["updatedAt"].as_str()?), &Rfc3339)
            .ok()?
            .unix_timestamp_nanos()
            .div_euclid(1_000_000);
        let overlay = match row["envName"].as_str().map(settings::trim) {
            None | Some("") => None,
            Some(name) => Some(config::overlay(name)??),
        };
        // Validate selector representability before any Docker request.
        apply(
            cmd.value("path"),
            cmd.value("project"),
            None,
            overlay.as_deref(),
            None,
            config::Engine::Compose,
        )?;
        let sources = Sources::observe(project, overlay.as_deref(), started, signal)?;
        // Status is advisory. An unavailable decryption key or an unresolved
        // service makes value comparison unknown. Retain the source clock,
        // never label an individual service stale without a comparison.
        let changed = match Record::read(&row["envFingerprint"]) {
            Some(record) => compare(
                project,
                compose,
                overlay.clone(),
                &record,
                sources.modern,
                config::Engine::Compose,
                signal,
            )
            .unwrap_or_default(),
            None => BTreeMap::new(),
        };
        if launch::document(&project.dir)?? != text {
            return None;
        }
        Some(Some(Self {
            state: launch::digest(&text),
            overlay,
            modified: sources.modified,
            changed,
        }))
    }

    pub fn report(
        &self,
        cmd: &Invocation,
        branch: Option<&str>,
        items: &[Row],
        current: &Self,
    ) -> Option<Report> {
        if self.state != current.state {
            return None;
        }
        current.describe(
            cmd.value("path"),
            cmd.value("project"),
            branch,
            items.iter().filter_map(running).collect(),
            config::Engine::Compose,
        )
    }

    fn describe(
        &self,
        path: Option<&str>,
        project: Option<&str>,
        branch: Option<&str>,
        running: HashSet<&str>,
        engine: config::Engine,
    ) -> Option<Report> {
        if running.is_empty() {
            return None;
        }
        let mut stale_services = Vec::new();
        let mut complete = true;
        for service in &running {
            match self.changed.get(*service) {
                Some(true) => stale_services.push((*service).to_owned()),
                Some(false) => (),
                None => complete = false,
            }
        }
        stale_services.sort_by(|a, b| output::locale_cmp(a, b));
        let reason = if !stale_services.is_empty() {
            Some("fingerprint_changed")
        } else if !complete && !self.modified.is_empty() {
            Some("sources_modified")
        } else {
            None
        };
        // Only Record::read can supply a changed service. It validates
        // every name against the same grammar as the apply command.
        let targeted =
            (engine == config::Engine::Compose && running.len() > 1 && stale_services.len() == 1)
                .then(|| stale_services[0].as_str());
        let apply_command = if reason.is_some() {
            Some(apply(
                path,
                project,
                branch,
                self.overlay.as_deref(),
                targeted,
                engine,
            )?)
        } else {
            None
        };
        Some(Report {
            stale: reason.is_some(),
            reason,
            stale_services,
            modified_sources: if reason.is_some() {
                self.modified.clone()
            } else {
                vec![]
            },
            apply_command,
            env_name: self.overlay.clone(),
        })
    }
}

/// A direct image run owns the entire instance. Reuse the source clocks
/// and comparison rules without suggesting a targeted Compose restart.
pub(crate) fn direct_freshness(
    project: &Project,
    cmd: &Invocation,
    branch: Option<&str>,
    overlay: Option<String>,
    entry: (
        &crate::saved::EnvRecord,
        &Record,
        Option<&config::GraphPlan>,
    ),
    running: HashSet<&str>,
    signal: &AtomicUsize,
) -> Option<Report> {
    let (receipt, record, graph) = entry;
    let started = receipt.started_ms()?;
    let sources = Sources::observe(project, overlay.as_deref(), started, signal)?;
    let changed = if let Some(plan) = graph {
        // Status must not unlock secrets. Use the reviewed source keys when
        // available and keep timestamp-only evidence advisory otherwise.
        let mut differences = BTreeMap::new();
        if let Some(values) = plan.values() {
            for service in &running {
                if let Some(inputs) = values.get(*service)
                    && let Some(changed) = record.changed(service, inputs)
                {
                    differences.insert((*service).to_owned(), changed);
                }
            }
        }
        plan.check(signal)?;
        differences
    } else {
        let compose = Compose::read(project, &project.root)?;
        compare(
            project,
            &compose,
            overlay.clone(),
            record,
            sources.modern,
            config::Engine::Native,
            signal,
        )
        .unwrap_or_default()
    };
    let observed = Observation {
        state: launch::digest(std::str::from_utf8(receipt.bytes()?).ok()?),
        overlay,
        modified: sources.modified,
        changed,
    };
    observed.describe(
        cmd.value("path"),
        cmd.value("project"),
        branch,
        running,
        config::Engine::Native,
    )
}

/// Project-wide status describes an already attributed Compose instance.
/// Use the checkout path for another repo and never borrow the enclosing
/// command's registry filter as the argument to env apply.
pub(crate) fn listing(
    project: &Project,
    label: &str,
    branch: Option<&str>,
    cwd: Option<&std::path::Path>,
    running: HashSet<&str>,
    cmd: &Invocation,
    signal: &AtomicUsize,
) -> Option<serde_json::Value> {
    if running.is_empty() || launch::document(&project.dir)?.is_none() {
        return None;
    }
    let compose = Compose::read(project, &project.root)?;
    let current = Observation::select(project, &compose, label, cmd, signal)??;
    if !project.unchanged() {
        return None;
    }
    let path = if cwd == Some(&project.root) {
        None
    } else {
        Some(project.root.to_str()?)
    };
    let r = current.describe(path, None, branch, running, config::Engine::Compose)?;
    Some(
        serde_json::json!({"stale":r.stale,"reason":r.reason,"stale_services":r.stale_services,
        "modified_sources":r.modified_sources,"apply_command":r.apply_command,"env_name":r.env_name}),
    )
}
