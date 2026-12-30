//! Daemon data is a runtime observation. Registration, machine policy,
//! route readiness and provider identity belong to this invocation.
use super::{Engines, autostart::Global, live, rows, status};
use crate::{
    cli::Invocation,
    compose, daemon, inputs, output,
    project::{self, registry},
};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path, sync::atomic::AtomicUsize};

pub(super) struct Hit {
    pub data: Value,
    pub profile: Value,
}

fn present(root: &Value, dir: &Value) -> Option<bool> {
    for path in [root, dir] {
        let path = Path::new(path.as_str()?);
        if !path.is_absolute() {
            return None;
        }
        if inputs::absent(path) {
            return Some(false);
        }
        path.metadata().ok()?;
    }
    Some(true)
}

fn overlay(
    data: &mut Value,
    request: &Request<'_>,
    projects: &[super::Project<'_>],
) -> Option<bool> {
    let mut current = HashMap::new();
    for project in projects {
        if current
            .insert(project.row["id"].as_str()?, project)
            .is_some()
        {
            return None;
        }
    }
    let reason = request.named_reason(projects)?;
    let policy = Global::read(request.registry)?;
    data["autostart_global"] = json!(policy);
    let mut provider = false;
    for row in data["projects"].as_array_mut()? {
        row.as_object()?;
        let entry = match &row["project_id"] {
            Value::Null if row["kind"] != "registered" => &Value::Null,
            Value::String(id) => {
                let project = current.remove(id.as_str())?;
                let entry = project.row;
                if entry["repoRoot"] != row["repo_root"]
                    || (row.get("project_dir").is_some()
                        && entry["projectDir"] != row["project_dir"])
                    || present(&entry["repoRoot"], &entry["projectDir"])?
                        == (row["status"] == "missing")
                {
                    return None;
                }
                // A daemon's environment can hide both project and global
                // choices. Reuse only observations from the same engine.
                let (engine, source) = request.engines.select(project.checkout.engine);
                if row["engine"] != engine
                    || (row["backend"] == "native" && engine == "compose")
                    || (row["backend"] == "compose" && engine == "native")
                {
                    return None;
                }
                row["engine_source"] = json!(source);
                if let Some(reason) = reason {
                    row["engine_reason"] = json!(reason);
                } else {
                    row.as_object_mut()?.remove("engine_reason");
                }
                entry
            }
            _ => return None,
        };
        row["autostart"] = json!(policy.project(entry));
        provider |= row["engine"] == "compose";
    }
    current.is_empty().then_some(provider)
}

fn enrich(
    data: &mut Value,
    request: &Request<'_>,
    mut projects: Vec<super::Project<'_>>,
) -> Option<()> {
    let raw = data["projects"].as_array_mut()?;
    if projects.len() != raw.len() {
        return None;
    }
    let index: HashMap<_, _> = raw
        .iter()
        .enumerate()
        .map(|(i, row)| Some((row["project_id"].as_str()?.to_owned(), i)))
        .collect::<Option<_>>()?;
    for p in &mut projects {
        let row = &raw[*index.get(p.row["id"].as_str()?)?];
        if row["project_dir"] != p.row["projectDir"]
            || row["engine"] != "compose"
            || p.checkout.native
            || !row["input_diagnostic"].is_null()
        {
            return None;
        }
        live::cached(p, row)?;
    }
    request.timings.measure("routes_ms", || {
        status::inspect(&mut projects, None, request.cmd, request.signal)
    })?;
    for mut p in projects {
        let row = &mut raw[*index.get(p.row["id"].as_str()?)?];
        let result = p.live.status.take()?;
        row["routes"] = json!(result.routes);
        if let Some(value) = result.env_freshness {
            row["env_freshness"] = value
        }
        if let Some(branches) = row.get_mut("branch_runtime").and_then(Value::as_array_mut) {
            for (branch, copy) in branches.iter_mut().zip(p.live.branches) {
                if let Some(value) = copy.env_freshness {
                    branch["env_freshness"] = value
                }
            }
        }
    }
    Some(())
}

pub(super) struct Request<'a> {
    pub cmd: &'a Invocation,
    pub filter: Option<&'a str>,
    pub registry: &'a Value,
    pub root: &'a Path,
    pub timings: &'a output::Timings,
    pub engines: &'a Engines,
    pub machine_reason: Option<&'static str>,
    pub signal: &'a AtomicUsize,
}

impl Request<'_> {
    // Without a pin the standard CLI may have made a project-specific
    // default choice before the request. Only a verified Compose choice
    // can reuse the observation. Native needs current boot evidence.
    fn named_reason(&self, projects: &[super::Project<'_>]) -> Option<Option<&'static str>> {
        if self.filter.is_none()
            || self.engines.environment.is_some()
            || crate::standard::identity().is_none()
        {
            return Some(None);
        }
        let [project] = projects else {
            return None;
        };
        match self.engines.project_choice(projects)? {
            Some(("compose", reason)) => Some(Some(reason)),
            Some(_) => None,
            None => match self.engines.select(project.checkout.engine) {
                ("compose", "project" | "global") => Some(None),
                _ => None,
            },
        }
    }

    fn finish(&self, mut data: Value) -> Option<Hit> {
        if self.cmd.flag("summary") && data["detail_level"] != "summary" {
            return None;
        }
        if data["projects"].as_array()?.iter().any(|row| {
            (row["engine"] == "native" || row["backend"] == "native")
                && (self.cmd.path == "status" || row["status"] == "unknown")
        }) {
            // The inventory worker does not probe guests. Resolve unknown
            // Native rows locally, but keep a matching observed listing.
            // Status always needs a fresh boot and HTTPS lease check.
            return None;
        }
        let doc = data.as_object_mut()?;
        doc.remove("state_token");
        let profile = doc.remove("profiling").unwrap_or(Value::Null);
        let projects = rows(self.registry, self.filter, self.engines)?;
        if self.filter.is_some()
            && (self.engines.environment.is_some() || crate::standard::identity().is_some())
        {
            let [project] = projects.as_slice() else {
                return None;
            };
            let [row] = data["projects"].as_array()?.as_slice() else {
                return None;
            };
            if !project.checkout.present
                || (!self.cmd.flag("summary") && row["project_dir"] != project.row["projectDir"])
            {
                return None;
            }
        }
        let compose = overlay(&mut data, self, &projects)?;
        let status = self.cmd.path == "status";
        let provider = if compose || status {
            compose::inventory::provider(self.signal)
        } else {
            None
        };
        for row in data["projects"].as_array_mut()? {
            row["provider"] = if row["engine"] == "compose" {
                json!(provider)
            } else {
                Value::Null
            };
        }
        if status {
            let (engine, engine_source) = self.engines.select(None);
            data["engine"] = json!(engine);
            data["engine_source"] = json!(engine_source);
            if let Some(reason) = self.machine_reason {
                data["engine_reason"] = json!(reason);
            } else {
                data.as_object_mut()?.remove("engine_reason");
            }
            data["provider"] = json!(provider);
            enrich(&mut data, self, projects)?;
        }
        Some(Hit { data, profile })
    }

    /// No request can carry a selector derived from an unregistered path.
    pub fn read(
        &self,
        query: &mut daemon::ProjectQuery,
        listing: super::Listing,
    ) -> Option<Option<Hit>> {
        if self.filter != self.cmd.value("project").map(crate::settings::trim)
            && !registry::entries(self.registry)
                .any(|(_, name)| project::slug(&name).as_deref() == self.filter)
        {
            return Some(None);
        }
        let data = query.read(
            self.root,
            self.cmd,
            self.filter,
            self.timings,
            self.signal,
            || {
                // Leave unsupported registrations to their owner before a request
                // or startup. Re-read local inputs after a miss to catch late changes.
                Global::read(self.registry)?;
                super::listing_rows(
                    self.registry,
                    self.filter,
                    self.engines,
                    listing,
                    Some(self.signal),
                )?;
                Some(())
            },
        )?;
        Some(data.and_then(|data| self.finish(data)))
    }
}
