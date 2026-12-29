//! A one-shot CLI observation for the empty sidebar. The snapshot has no
//! paths, service commands or instance keys, so it can't target an action.
use serde::Deserialize;

use super::{CliRunner, LiveSource, checked_cli_runner};

pub struct Inventory {
    pub rows: Vec<Item>,
    pub missing: usize,
    pub runtime_ok: bool,
}

pub struct Item {
    pub name: String,
    pub status: &'static str,
    pub registered: bool,
}

#[derive(Deserialize)]
struct Observation {
    observe: bool,
    runtime_requested: bool,
    runtime_ok: bool,
    projects: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    name: String,
    status: String,
    backend: String,
    runtime_status: Option<String>,
    state: Option<String>,
}

impl Observation {
    fn inventory(self) -> Option<Inventory> {
        if !self.observe || !self.runtime_requested {
            return None;
        }
        let mut rows = Vec::new();
        let mut missing = 0;
        for entry in self.projects {
            if entry.status == "missing" {
                missing += 1;
                continue;
            }
            let registered = entry.status != "unregistered";
            let runtime = entry.runtime_status.as_deref();
            let status = if !self.runtime_ok || entry.backend != "compose" {
                "Unknown"
            } else {
                match (entry.state.as_deref(), runtime) {
                    (Some("failed"), _) => "Failed",
                    (Some("degraded"), _) => "Degraded",
                    (Some("starting"), _) => "Starting",
                    (Some("stopping"), _) => "Stopping",
                    (Some("running"), _) | (None, Some("running")) => "Running",
                    (Some("stopped"), _) | (None, Some("stopped")) => "Stopped",
                    (Some("unknown") | None, Some("not_configured")) => "Not configured",
                    _ => "Unknown",
                }
            };
            let name: String = entry
                .name
                .chars()
                .take(120)
                .filter(|c| {
                    !c.is_control()
                        && !matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                })
                .collect();
            rows.push(Item {
                name: if name.trim().is_empty() {
                    "Unnamed project".into()
                } else {
                    name
                },
                status,
                registered,
            });
        }
        rows.sort_by(|a, b| {
            (a.status != "Running", &a.name).cmp(&(b.status != "Running", &b.name))
        });
        Some(Inventory {
            rows,
            missing,
            runtime_ok: self.runtime_ok,
        })
    }
}

pub(super) fn read(runner: CliRunner) -> Option<Inventory> {
    let (checked, _) = checked_cli_runner(&runner.fixed()).ok()?;
    let cwd = crate::doctor::neutral_dir(&["/".into()])?;
    checked
        .with_cwd(cwd)
        .run_schema_json::<Observation>(
            &[
                "projects",
                "--observe",
                "--runtime",
                "--all",
                "--summary",
                "--json",
            ],
            None,
            LiveSource::READ,
            "hack.projects.observe.v1",
        )
        .ok()?
        .inventory()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn inventory(live: bool) -> Inventory {
        serde_json::from_value::<Observation>(json!({
            "observe": true, "runtime_requested": true, "runtime_ok": live,
            "projects": [
                {"name":"lost","backend":"unknown","status":"missing"},
                {"name":"web","backend":"compose","status":"stopped","runtime_status":"stopped","state":"failed"},
                {"name":"un\nlisted\u{202e}","backend":"compose","status":"unregistered","runtime_status":"running"},
                {"name":"other","backend":"native","status":"stopped","runtime_status":"stopped"},
                {"name":"new","backend":"compose","status":"running","runtime_status":"running","state":"unknown"},
                {"name":"newer","backend":"compose","status":"stopped","runtime_status":"stopped","state":"unrecognized"}
            ]
        })).unwrap().inventory().unwrap()
    }

    #[test]
    fn registration_is_separate_from_runtime_status() {
        let items = inventory(true);
        assert_eq!(items.missing, 1);
        assert_eq!(
            items
                .rows
                .iter()
                .map(|r| (r.name.as_str(), r.status, r.registered))
                .collect::<Vec<_>>(),
            [
                ("unlisted", "Running", false),
                ("new", "Unknown", true),
                ("newer", "Unknown", true),
                ("other", "Unknown", true),
                ("web", "Failed", true)
            ]
        );
    }

    #[test]
    fn runtime_failure_never_reports_stale_or_stopped_status() {
        let items = inventory(false);
        assert!(!items.runtime_ok);
        assert!(items.rows.iter().all(|r| r.status == "Unknown"));
        assert!(
            serde_json::from_value::<Observation>(json!({
                "observe":true,"runtime_requested":true,"runtime_ok":true
            }))
            .is_err()
        );
    }
}
