//! Human output uses the same project, runtime and branch evidence as JSON.
use super::{Observation, Project};
use crate::{
    output::{self, display},
    routes::Ready,
};
use serde_json::Value;
use std::io::{self, Write};

fn state(running: usize, total: usize) -> &'static str {
    match (running, total) {
        (_, 0) => "not running",
        (0, _) => "stopped",
        (n, m) if n == m => "running",
        _ => "mixed",
    }
}
fn number(v: Option<usize>) -> String {
    v.map_or_else(|| "—".into(), |v| v.to_string())
}

fn stale(env: &Value) -> Option<(String, &str)> {
    if env["stale"] != true {
        return None;
    }
    let list = |field: &str| {
        env[field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let services = list("stale_services");
    let sources = list("modified_sources");
    let message = if !services.is_empty() {
        format!("Env changed since this instance started ({services})")
    } else if !sources.is_empty() {
        format!("Env sources changed since this instance started ({sources})")
    } else {
        "Env sources changed since this instance started".to_owned()
    };
    Some((message, env["apply_command"].as_str()?))
}

fn routes(out: &mut dyn Write, items: &[Ready], color: bool) -> io::Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    writeln!(out, "\nRoutes")?;
    let mut fixes = Vec::new();
    let mut rows = Vec::new();
    for route in items {
        let up = match route.serving {
            Some(true) => "serving",
            Some(false) => "not serving",
            None => "unknown",
        };
        let dns = if route.dns == "wrong_address" {
            "wrong address"
        } else {
            route.dns
        };
        rows.push([
            route.url.as_str(),
            route.service.as_deref().unwrap_or(""),
            up,
            dns,
            route.loopback_url.as_deref().unwrap_or(""),
        ]);
        if let Some(command) = route.dns_fix_command.as_deref()
            && !fixes.contains(&("Fix DNS", command))
        {
            fixes.push(("Fix DNS", command));
        }
    }
    display::write_table(
        &mut *out,
        ["Route", "Service", "Serving", "DNS", "Loopback"],
        &rows,
        color,
    )?;
    if !fixes.is_empty() {
        display::write_kv(out, "", &fixes)?;
    }
    Ok(())
}

impl Project<'_> {
    fn details(&self, out: &mut dyn Write, branch: Option<&str>, color: bool) -> io::Result<()> {
        writeln!(out, "\n{}", self.name)?;
        let mut meta = vec![("Status", self.status())];
        if let Some(branch) = branch {
            meta.push(("Branch", branch));
        }
        let advisory;
        if let Some((why, command)) = self
            .live
            .status
            .as_ref()
            .and_then(|s| s.env_freshness.as_ref())
            .and_then(stale)
        {
            advisory = format!("stale ({why}) — apply with: {command}");
            meta.push(("Env", &advisory));
        }
        for (label, value) in [
            ("Project id", self.row["id"].as_str()),
            ("Dev host", self.host()),
            ("Repo root", self.row["repoRoot"].as_str()),
            ("Project dir", self.row["projectDir"].as_str()),
        ] {
            if let Some(value) = value.filter(|v| !v.is_empty()) {
                meta.push((label, value));
            }
        }
        if self.checkout.present {
            meta.extend([("Ownership", "local:user"), ("Managed by", "local")]);
        }
        if let Some(info) = &self.live.caddy {
            meta.push(("Caddy IP", info));
        }
        display::write_kv(&mut *out, "", &meta)?;
        self.services(out, color)?;
        if let Some(status) = &self.live.status {
            routes(out, &status.routes, color)?;
        }
        if let Some(lifecycle) = &self.checkout.lifecycle {
            lifecycle.render(out, color)?;
        }
        if let Some(Some(meta)) = &self.live.meta {
            meta.render(out, color)?;
        }
        self.branches(out, color)
    }

    fn services(&self, out: &mut dyn Write, color: bool) -> io::Result<()> {
        let defined = self.checkout.services.as_deref().unwrap_or_default();
        let runtime = self.live.runtime();
        let mut names = defined
            .iter()
            .chain(runtime.into_iter().flat_map(|r| r.services.keys()))
            .collect::<Vec<_>>();
        names.sort_by(|a, b| output::locale_cmp(a, b));
        names.dedup();
        let mut rows = Vec::new();
        for name in names {
            let all = runtime
                .and_then(|r| r.services.get(name))
                .map(Vec::as_slice)
                .unwrap_or_default();
            let total = all.len();
            let running = all.iter().filter(|m| m.base["State"] == "running").count();
            let defined = if defined.contains(name) { "yes" } else { "" };
            let (count, state, status) = if self.live.available {
                let state = state(running, total);
                let status = all
                    .first()
                    .and_then(|m| m.base["Status"].as_str())
                    .unwrap_or(state);
                (format!("{running}/{total}"), state, status)
            } else {
                ("—".into(), "unknown", "runtime unavailable")
            };
            rows.push((name, defined, count, state, status));
        }
        let cells = rows
            .iter()
            .map(|(n, d, c, s, t)| [n.as_str(), *d, c.as_str(), *s, *t])
            .collect::<Vec<_>>();
        display::write_table(
            out,
            ["Service", "Defined", "Running", "State", "Status"],
            &cells,
            color,
        )
    }

    fn branches(&self, out: &mut dyn Write, color: bool) -> io::Result<()> {
        if self.live.branches.is_empty() {
            return Ok(());
        }
        let mut all = self.live.branches.iter().collect::<Vec<_>>();
        all.sort_by(|a, b| output::locale_cmp(&a.branch, &b.branch));
        let mut warnings = vec![];
        let mut rows = vec![];
        for b in all {
            let up = b.runtime.running();
            let total = b.runtime.services.len();
            let dir = b.runtime.dir().and_then(|d| d.to_str()).unwrap_or("");
            rows.push((
                b.branch.as_str(),
                state(up, total),
                format!("{up}/{total}"),
                dir,
            ));
            if let Some((message, cmd)) = b.env_freshness.as_ref().and_then(stale) {
                warnings.push(format!(
                    "Branch \"{}\": {message}. Apply with: {cmd}",
                    b.branch
                ));
            }
        }
        let cells = rows
            .iter()
            .map(|(b, s, n, d)| [*b, *s, n.as_str(), *d])
            .collect::<Vec<_>>();
        writeln!(out, "\nBranch instances")?;
        display::write_table(
            &mut *out,
            ["Branch", "State", "Services", "Working Dir"],
            &cells,
            color,
        )?;
        if !warnings.is_empty() {
            writeln!(out, "\nStale branch env")?;
            for warning in warnings {
                display::wrapped(&mut *out, &warning, 80)?;
            }
        }
        Ok(())
    }
}

impl Observation<'_> {
    pub(in crate::projects) fn render(
        &self,
        out: &mut dyn Write,
        details: bool,
        color: bool,
    ) -> io::Result<()> {
        if let Some(engine) = &self.engine {
            let source = match engine.engine_source {
                "environment" => "HACK_RUNTIME_BACKEND",
                other => other,
            };
            display::write_kv(&mut *out, "", &[("Engine", &format!("Compose ({source})"))])?;
        }
        if let Some(message) = &self.runtime.runtime_error {
            display::panel(&mut *out, "Runtime unavailable", message, 80)?;
        }
        if self.projects.projects.is_empty() {
            let message = if let Some(filter) = self.filter {
                format!("No projects matched: {filter}")
            } else if self.filter_redacted {
                "No projects matched the --project filter.".into()
            } else if let Some(branch) = self.branch {
                format!("No projects found with branch instance: {branch}")
            } else {
                "No projects found.".into()
            };
            return display::panel(&mut *out, "Projects", &message, 80);
        }
        if self.autostart_global.paused {
            display::panel(
                &mut *out,
                "Always-on",
                "Always-on is paused for all projects. Resume with: hack autostart resume",
                80,
            )?;
        }
        let mut rows = Vec::new();
        for p in self.projects.projects {
            let defined = p.checkout.services.as_ref().map(Vec::len);
            let running = p
                .live
                .available
                .then(|| p.live.runtime().map_or(0, |r| r.running()));
            let services = format!("{}/{}", number(running), number(defined));
            let policy = self.autostart_global.project(p.row);
            let (auto, last) = policy.description();
            rows.push((p, auto, last, services));
        }
        let cells = rows
            .iter()
            .map(|(p, auto, last, services)| {
                [
                    p.name.as_str(),
                    p.status(),
                    *auto,
                    last.as_str(),
                    services.as_str(),
                    p.host().unwrap_or(""),
                    p.row["repoRoot"].as_str().unwrap_or(""),
                ]
            })
            .collect::<Vec<_>>();
        writeln!(out, "\nProjects")?;
        display::write_table(
            &mut *out,
            [
                "Name",
                "Status",
                "Autostart",
                "Last autostart",
                "Services",
                "Dev Host",
                "Repo Root",
            ],
            &cells,
            color,
        )?;
        if details {
            for project in self.projects.projects {
                project.details(out, self.branch, color)?;
            }
        }
        Ok(())
    }
}
