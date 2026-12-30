//! Keep runtime sampling separate from projection. The daemon reuses the
//! same view, checkout selection and registration plan as a direct read.
//! Registry and intent are read anew even for a warm runtime snapshot.
use super::{
    Engines, Listing, autostart, direct, listing_rows, live, meta, registry, sessions, view,
};
use crate::{cli::CLI, output, project, settings};
use serde_json::{Value, json};
use std::{ffi::OsString, sync::atomic::AtomicUsize, time::Instant};

#[derive(Default, Debug)]
pub(crate) struct Query {
    pub filter: Option<String>,
    pub global: bool,
    pub all: bool,
    pub meta: bool,
    pub summary: bool,
    pub profile: bool,
}

pub(crate) struct Snapshot {
    scan: live::Scan,
    sampled: Instant,
    phases: Value,
    pub inspect_ids: usize,
    pub inspect_calls: usize,
}

fn invocation(global: bool, all: bool) -> Option<crate::cli::Invocation> {
    let mut words = vec![
        OsString::from("projects"),
        "--json".into(),
        "--no-daemon".into(),
        "--no-interactive".into(),
    ];
    if global {
        words.push("--include-global".into())
    }
    if all {
        words.push("--all".into())
    }
    CLI.parse(&words)
}

fn lookup(name: &str) -> String {
    name.bytes()
        .filter(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        .map(|c| char::from(c.to_ascii_lowercase()))
        .collect()
}

impl Snapshot {
    pub fn refresh(signal: &AtomicUsize) -> Option<Self> {
        let timings = output::Timings::new(true);
        let scan = live::scan(signal, &invocation(true, true)?, &timings)?;
        let sampled = Instant::now();
        if scan.available {
            let path = settings::config_path()?.with_file_name("projects.json");
            let root = path.parent()?;
            let data = registry::read(&path)?;
            if let Some(mut edit) = direct::Plan::new(&data, &path)
                && edit.runtime(&scan, root, signal).is_some()
            {
                // A concurrent writer wins. Every read below reloads the registry.
                let _ = edit.finish(root, signal);
            }
        }
        Some(Self {
            scan,
            sampled,
            phases: timings.phases(),
            inspect_ids: timings.inspected.get().0,
            inspect_calls: timings.inspected.get().1,
        })
    }

    pub fn health(&self) -> Value {
        serde_json::to_value(&self.scan.report).unwrap_or_default()
    }
    pub fn phases(&self) -> &Value {
        &self.phases
    }

    pub fn ps(&self, compose: &str, project: &str, branch: Option<&str>) -> Value {
        let mut doc = self.health();
        let runtime = self.scan.pool.get(compose).or_else(|| {
            let key = lookup(compose);
            if key.is_empty() {
                return None;
            }
            let mut matches = self
                .scan
                .pool
                .values()
                .filter(|item| lookup(&item.project) == key);
            let first = matches.next()?;
            matches.next().is_none().then_some(first)
        });
        let mut items = Vec::new();
        if let Some(runtime) = runtime {
            for (service, members) in &runtime.services {
                for member in members {
                    let field = |key: &str| member.base[key].as_str().unwrap_or_default();
                    items.push((service, field("Names"), field("Status"), field("Ports")));
                }
            }
        }
        items.sort_by(|a, b| {
            output::locale_cmp(a.0, b.0).then_with(|| output::locale_cmp(a.1, b.1))
        });
        doc["project"] = json!(project);
        doc["branch"] = json!(branch);
        doc["composeProject"] = json!(compose);
        doc["items"] = Value::Array(
            items
                .into_iter()
                .map(|(s, n, t, p)| json!({"Service":s,"Name":n,"Status":t,"Ports":p}))
                .collect(),
        );
        doc
    }

    pub fn projects(&self, query: &Query, signal: &AtomicUsize) -> Option<Value> {
        let timings = output::Timings::new(query.profile);
        let cmd = invocation(query.global, query.all)?;
        let path = settings::config_path()?;
        let engines = Engines::read(&path, None)?;
        let registry = path.with_file_name("projects.json");
        let data = timings.measure("registry_ms", || registry::read(&registry))?;
        let global = autostart::Global::read(&data)?;
        let filter = query
            .filter
            .as_deref()
            .map(project::selector)
            .transpose()
            .ok()?;
        let mut projects = timings.measure("project_views_ms", || {
            listing_rows(
                &data,
                filter.as_deref(),
                &engines,
                Listing::ObserveRuntime,
                Some(signal),
            )
        })?;
        // Only the Docker scan is cached. A metadata-only view cannot
        // establish linked checkout ownership or the state of a Native VM.
        // An automatic selection with saved Direct state still needs the
        // invoking CLI's machine decision, which a daemon cannot assume.
        if engines.environment.is_none()
            && engines.global.is_none()
            && projects
                .iter()
                .any(|p| p.checkout.engine.is_none() && super::direct_candidate(p.row))
        {
            return None;
        }
        // The inventory worker also serves Compose ps and long polls. It
        // must never wait for a guest. Desktop reads Native ps separately
        // after showing the list, and the CLI observes its own live targets.
        for p in &mut projects {
            if engines.select(p.checkout.engine).0 == "native" {
                p.live.observation = Some(crate::native::direct::listing::Observation::Unavailable);
            }
        }
        if crate::process::interrupted_exit(signal).is_some() {
            return None;
        }
        let mut scan = self.scan.clone();
        if !query.global {
            let home = settings::home()?;
            scan.pool
                .retain(|_, item| !item.dir().is_some_and(|dir| dir.starts_with(&home)));
        }
        let runtime = live::project(
            scan,
            &mut projects,
            &engines,
            &data,
            &cmd,
            filter.as_deref(),
        )?;
        let all = timings
            .measure("sessions_ms", || sessions::read(signal, None, None))
            .ok()?;
        if query.meta {
            for item in &mut projects {
                item.live.meta = Some(if item.row.is_null() || item.checkout.native {
                    None
                } else {
                    Some(meta::Meta::read(item, &all, signal)?)
                });
            }
        }
        if registry::read(&registry).as_ref() != Some(&data)
            || Engines::read(&path, None)?.global != engines.global
            || crate::process::interrupted_exit(signal).is_some()
        {
            return None;
        }
        let observation = view::Observation {
            engine: None,
            branch: None,
            autostart_global: &global,
            observe: false,
            runtime_requested: None,
            detail_level: query.summary.then_some("summary"),
            generated_at: output::now(),
            filter: filter.as_deref(),
            filter_redacted: false,
            include_global: query.global,
            include_unregistered: query.all,
            include_meta: query.meta,
            runtime,
            projects: view::Rows {
                timings: &timings,
                projects: &projects,
                summary: query.summary,
                global: &global,
                engines: &engines,
                sessions: &all,
            },
            schema: None,
        };
        let mut doc = serde_json::to_value(observation).ok()?;
        if query.profile {
            doc["profiling"] = json!({"source":"daemon","cache_age_ms":self.sampled.elapsed().as_millis(),"request_phases_ms":timings.phases(),"last_refresh_phases_ms":self.phases});
        }
        Some(doc)
    }
}
