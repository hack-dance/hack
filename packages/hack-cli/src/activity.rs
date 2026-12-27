//! The activity file is untrusted, including rows written by a newer CLI.
//! Project only the public record fields. No log line or path is a diagnostic.
mod append;
mod lifecycle;
mod lock;
mod read;
pub use lifecycle::Lifecycle;

use crate::{cli::Invocation, output, project, settings};
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};
use std::{io, process::ExitCode, sync::LazyLock};

const FILE: &str = "activity.jsonl";
const LIMIT: usize = 10_000;

#[derive(Deserialize)]
struct Catalog {
    actions: Vec<String>,
    backends: Vec<String>,
    origins: Vec<String>,
    #[serde(rename = "agentMarkers")]
    agent_markers: Vec<String>,
    outcomes: Vec<String>,
    errors: Vec<String>,
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../activity.json")).expect("generated activity catalog")
});

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    v: u8,
    ts: String,
    project: Option<String>,
    branch: Option<String>,
    action: String,
    origin: String,
    backend: Option<String>,
    outcome: String,
    error_code: Option<String>,
    phase: Option<String>,
    failed_services: Vec<String>,
    duration_ms: Number,
}

fn token(text: &str, phase: bool) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b) || phase && b == b':')
}
fn name(text: &str) -> bool {
    token(text, false) && text.as_bytes()[0].is_ascii_alphanumeric()
}

impl Record {
    fn parse(line: &[u8]) -> Option<Self> {
        let mut value: Value = serde_json::from_slice(line).ok()?;
        if value.get("v")?.as_f64()? != 1.0 {
            return None;
        }
        // These two nullable fields are required even on older v1 records.
        value.get("project")?;
        value.get("branch")?;
        value["v"] = Value::from(1);
        let mut row: Self = serde_json::from_value(value).ok()?;
        let ms = row.duration_ms.as_f64()?;
        if !CATALOG.actions.contains(&row.action)
            || !CATALOG.origins.contains(&row.origin)
            || !CATALOG.outcomes.contains(&row.outcome)
            || row.project.as_deref().is_some_and(|n| !name(n))
            || row.branch.as_deref().is_some_and(|n| !name(n))
            || row
                .backend
                .as_ref()
                .is_some_and(|s| !CATALOG.backends.contains(s))
            || row
                .error_code
                .as_ref()
                .is_some_and(|s| !CATALOG.errors.contains(s))
            || row
                .phase
                .as_deref()
                .is_some_and(|s| !token(s, true) || !s.as_bytes()[0].is_ascii_alphanumeric())
            || row.failed_services.len() > 32
            || row.failed_services.iter().any(|s| !token(s, false))
            || !ms.is_finite()
            || ms < 0.0
            || !row.ts.bytes().any(|b| b.is_ascii_digit())
        {
            return None;
        }
        if ms.fract() == 0.0 && ms <= 9_007_199_254_740_991.0 {
            row.duration_ms = Number::from(ms as u64);
        }
        Some(row)
    }

    fn format(&self) -> String {
        let mut line = format!(
            "{}  {:<7}  {:<11}  {:<9}  {:<7}  {}  ",
            self.ts,
            self.action,
            self.outcome,
            self.origin,
            self.backend.as_deref().unwrap_or("-"),
            output::duration(self.duration_ms.as_f64().unwrap_or_default() / 1000.0)
        );
        if let Some(project) = &self.project {
            line.push_str(project);
            if let Some(branch) = &self.branch {
                line.push_str(&format!(" ({branch})"));
            }
        } else {
            line.push_str("(unregistered project)");
        }
        if let Some(code) = &self.error_code {
            line.push_str(&format!("  error: {code}"));
        }
        if let Some(phase) = &self.phase {
            line.push_str(&format!("  phase: {phase}"));
        }
        if !self.failed_services.is_empty() {
            line.push_str(&format!("  failed: {}", self.failed_services.join(", ")));
        }
        line
    }
}

fn error(json: bool, code: &'static str, message: &str) -> io::Result<ExitCode> {
    if json {
        output::failure(true, code, message)
    } else {
        output::diagnostic(message);
        Ok(ExitCode::FAILURE)
    }
}

pub fn show(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["json", "project", "limit", "no-interactive"]) {
        return None;
    }
    let json = cmd.flag("json");
    let managed = match settings::activated_cli_home() {
        Ok(h) => h,
        Err(msg) => return Some(output::failure(json, "E_CONFIG_INVALID", msg)),
    };
    let limit = settings::trim(cmd.value("limit").unwrap_or("50"));
    let Some(limit) = limit.parse::<usize>().ok().filter(|v| {
        *v <= LIMIT && !limit.starts_with('0') && limit.bytes().all(|b| b.is_ascii_digit())
    }) else {
        return Some(error(
            json,
            "E_USAGE",
            "--limit must be a whole number from 1 to 10000.",
        ));
    };
    let unreadable = || {
        Some(error(
            json,
            "E_PATH_CONFLICT",
            "Cannot read the activity log (it is not this user's regular file, or it could not be read).",
        ))
    };
    if managed.is_none() && settings::cli_home_error().is_some() {
        return unreadable();
    }
    let home = managed.or_else(settings::home)?;
    let filter = cmd
        .value("project")
        .map(|s| project::slug(&s.to_lowercase()));
    let entries = match read::recent(&home.join(FILE), limit, filter) {
        Ok(entries) => entries?,
        Err(_) => return unreadable(),
    };
    #[derive(Serialize)]
    struct Activity {
        version: u8,
        entries: Vec<Record>,
        schema: &'static str,
    }
    let result = if json {
        output::result(Activity {
            version: 1,
            entries,
            schema: "hack.activity.v1",
        })
    } else if entries.is_empty() {
        output::text("No activity recorded yet.")
    } else {
        entries
            .iter()
            .try_for_each(|row| output::text(&row.format()))
    };
    Some(result.map(|()| ExitCode::SUCCESS))
}
