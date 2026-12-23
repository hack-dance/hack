//! Project observation is read-only. An autostart marker is a view of
//! saved intent, never authority to start a service. Run and boot IDs
//! are private even when a newer version added fields to the marker.
pub(crate) mod change;
mod login;
pub(crate) use login::Login;
mod model;
mod pass;
mod trust;
use crate::{cli::Invocation, output, project::registry, settings};
pub use change::change;
#[cfg(target_os = "linux")]
pub(crate) use pass::account_home;
pub(crate) use pass::login_pass;
pub use pass::run;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::{io, process::ExitCode};
pub(crate) use trust::Tree as TrustedTree;

#[derive(Default, Serialize)]
pub(super) struct Global<'a> {
    pub paused: bool,
    login_run: Run<'a>,
    service_ready: bool,
}

#[derive(Default, Serialize)]
struct Run<'a> {
    in_progress: bool,
    waiting_for_engine: bool,
    started_at: Option<&'a str>,
    pending: Vec<&'a str>,
    started: Vec<&'a str>,
    failed: Vec<&'a str>,
}

fn optional_text(value: &Value) -> Option<Option<&str>> {
    if value.is_null() {
        Some(None)
    } else {
        value.as_str().map(Some)
    }
}

fn ids<'a>(value: &'a Value, remaining: &mut usize) -> Option<Vec<&'a str>> {
    let values = value.as_array()?;
    *remaining = remaining.checked_sub(values.len())?;
    values
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|s| (1..=128).contains(&s.encode_utf16().count()))
        })
        .collect()
}

fn login(value: &Value) -> Option<Run<'_>> {
    let run = optional_text(value.get("runId")?)?;
    let boot = optional_text(value.get("bootId")?)?;
    let in_progress = value.get("inProgress")?.as_bool()?;
    let waiting_for_engine = value
        .get("waitingForEngine")
        .map_or(Some(false), Value::as_bool)?;
    let started_at = optional_text(value.get("startedAt")?)?;
    if in_progress
        && [run, boot, started_at]
            .iter()
            .any(|s| s.is_none_or(str::is_empty))
    {
        return None;
    }
    let mut remaining = 1000;
    Some(Run {
        in_progress,
        waiting_for_engine,
        started_at,
        pending: ids(value.get("pending")?, &mut remaining)?,
        started: ids(value.get("started")?, &mut remaining)?,
        failed: ids(value.get("failed")?, &mut remaining)?,
    })
}

fn service() -> Option<bool> {
    if settings::var("HACK_DAEMON_AUTOSTART_DISABLE")? == "1"
        || !settings::var("HACK_CANDIDATE_ENTRYPOINT")?.is_empty()
    {
        return Some(false);
    }
    let manager = if cfg!(target_os = "macos") {
        "LAUNCHD"
    } else if cfg!(target_os = "linux") {
        "SYSTEMD"
    } else {
        return Some(false);
    };
    if settings::var(&format!("HACK_{manager}_DISABLE"))? == "1" {
        return Some(false);
    }
    let home = PathBuf::from(settings::var("HOME")?);
    if !home.is_absolute() {
        return None;
    }
    let selected = settings::home()?;
    if selected
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return None;
    }
    if selected != home.join(".hack")
        && settings::var(&format!("HACK_{manager}_ALLOW_ISOLATED_HOME"))? != "1"
    {
        return Some(false);
    }
    let path = if cfg!(target_os = "macos") {
        home.join("Library/LaunchAgents/dance.hack.hackd.plist")
    } else {
        let xdg = PathBuf::from(settings::var("XDG_CONFIG_HOME")?);
        let config = if xdg.is_absolute() {
            xdg
        } else {
            home.join(".config")
        };
        config.join("systemd/user/hackd.service")
    };
    Some(path.exists())
}

impl<'a> Global<'a> {
    pub fn read(registry: &'a Value) -> Option<Self> {
        let mut view = Self {
            service_ready: service()?,
            ..Self::default()
        };
        if let Some(saved) = registry.get("autostartGlobal") {
            let run = login(&saved["loginRun"]);
            if let (Some(paused), Some(run)) = (saved["paused"].as_bool(), run) {
                if let Some(date) = run.started_at {
                    // The existing reader also accepts historical date
                    // spellings. Defer these to that parser.
                    time::OffsetDateTime::parse(
                        date,
                        &time::format_description::well_known::Rfc3339,
                    )
                    .ok()?;
                }
                view.paused = paused;
                view.login_run = run;
            } else {
                view.paused = true;
            }
        }
        Some(view)
    }

    pub fn project(&self, row: &'a Value) -> Intent<'a> {
        let pending = (self.login_run.in_progress || self.login_run.waiting_for_engine)
            && self
                .login_run
                .pending
                .contains(&row["id"].as_str().unwrap_or_default());
        let mut result = Intent {
            enabled: false,
            state: "off",
            paused_reason: None,
            failures: Failures::default(),
            max_failures: 3,
            branch: None,
            paused: false,
            last_result: None,
        };
        let Some(marker) = row.get("autostart") else {
            return result;
        };
        result.enabled = true;
        let Some((branch, paused, last)) = parse_marker(marker) else {
            result.state = "needs_attention";
            result.paused = true;
            result.last_result = Some(Last {
                status: "skipped",
                reason: Some("invalid_marker"),
                at: "1970-01-01T00:00:00.000Z",
            });
            return result;
        };
        let invalid = match &marker["invalid"] {
            Value::Null => false,
            Value::Bool(v) => *v,
            Value::Number(n) => n.as_f64() != Some(0.0),
            Value::String(s) => !s.is_empty(),
            Value::Array(_) | Value::Object(_) => true,
        };
        result.branch = branch;
        result.paused = paused;
        result.last_result = last;
        result.state = if invalid {
            "needs_attention"
        } else if paused || self.paused {
            "paused"
        } else if pending {
            "starting"
        } else {
            "on"
        };
        result.paused_reason = (paused && !invalid).then_some("manual_stop");
        result
    }
}

#[derive(Serialize)]
struct Listing<'a> {
    action: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting_for_engine: Option<bool>,
    autostart_global: Global<'a>,
    projects: Vec<Entry<'a>>,
    schema: &'static str,
}

#[derive(Serialize)]
struct Entry<'a> {
    project_id: &'a str,
    name: String,
    autostart: Intent<'a>,
}

impl<'a> Listing<'a> {
    fn new(data: &'a Value, action: &'static str, chosen: Option<usize>) -> Option<Self> {
        let global = Global::read(data)?;
        let mut projects = registry::entries(data)
            .enumerate()
            .filter(|(i, (row, _))| {
                chosen.map_or_else(|| row.get("autostart").is_some(), |n| n == *i)
            })
            .map(|(_, (row, name))| {
                Some(Entry {
                    project_id: row["id"].as_str()?,
                    name,
                    autostart: global.project(row),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        if action == "list" {
            projects.sort_by(|a, b| {
                output::locale_cmp(&a.name, &b.name)
                    .then_with(|| output::locale_cmp(a.project_id, b.project_id))
            });
        }
        Some(Self {
            action,
            waiting_for_engine: (action == "run").then_some(false),
            autostart_global: global,
            projects,
            schema: "hack.autostart.v1",
        })
    }
}

pub fn list(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["json", "no-interactive"]) {
        return None;
    }
    let json = cmd.flag("json");
    let path = match settings::activated_cli_home() {
        Ok(Some(home)) => home.join("projects.json"),
        Ok(None) => settings::config_path()?.with_file_name("projects.json"),
        Err(msg) => return Some(output::failure(json, "E_CONFIG_INVALID", msg)),
    };
    let data = registry::read(&path)?;
    let listing = Listing::new(&data, "list", None)?;
    if json {
        return Some(output::result(listing).map(|_| ExitCode::SUCCESS));
    }
    let Listing {
        autostart_global: global,
        projects,
        ..
    } = listing;
    let rows = projects
        .iter()
        .map(|entry| {
            let intent = &entry.autostart;
            let last = intent.last_result.as_ref();
            [
                entry.name.as_str(),
                intent.branch.unwrap_or("base"),
                intent.state,
                last.map_or("not attempted", |l| l.status),
                last.and_then(|l| l.reason).unwrap_or(""),
            ]
        })
        .collect::<Vec<_>>();
    let paused = global.paused.then_some((
        "Always-on",
        "Always-on is paused for all projects. Resume with: hack autostart resume",
    ));
    Some(
        output::display::table(
            ["Project", "Branch", "Autostart", "Last result", "Reason"],
            &rows,
            paused,
            settings::color()?,
        )
        .map(|()| ExitCode::SUCCESS),
    )
}

#[derive(Default, Serialize)]
struct Failures {
    count: u8,
    last_at: (),
    failed_services: [(); 0],
    last_error_code: (),
}

#[derive(Serialize)]
pub(super) struct Intent<'a> {
    enabled: bool,
    state: &'static str,
    paused_reason: Option<&'static str>,
    failures: Failures,
    max_failures: u8,
    branch: Option<&'a str>,
    paused: bool,
    last_result: Option<Last<'a>>,
}

#[derive(Serialize, Deserialize)]
struct Last<'a> {
    status: &'a str,
    reason: Option<&'a str>,
    at: &'a str,
}

fn parse_marker(value: &Value) -> Option<(Option<&str>, bool, Option<Last<'_>>)> {
    let branch = optional_text(value.get("branch")?)?;
    let paused = value.get("paused")?.as_bool()?;
    optional_text(value.get("lastAttemptBootId")?)?;
    let last = match value.get("lastResult")? {
        Value::Null => None,
        detail if detail.get("reason").is_some() => {
            let last = Last::deserialize(detail).ok()?;
            if !matches!(
                last.status,
                "started" | "skipped" | "already_running" | "failed"
            ) {
                return None;
            }
            Some(last)
        }
        _ => return None,
    };
    Some((branch, paused, last))
}

impl Intent<'_> {
    pub fn description(&self) -> (&'static str, String) {
        let state = if self.enabled { self.state } else { "" };
        let last = self
            .last_result
            .as_ref()
            .map(|last| match last.reason.filter(|s| !s.is_empty()) {
                Some(reason) => format!("{}: {reason}", last.status),
                None => last.status.to_owned(),
            })
            .unwrap_or_default();
        (state, last)
    }
}
