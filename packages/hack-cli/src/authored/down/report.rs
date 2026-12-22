//! Preserve the public down report. A finished job was not stopped by down.
//! Advisory shutdown timings, if any, come from this run's final journal.
use super::*;

#[derive(Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Timeout {
    service: String,
    wait_ms: u64,
}

pub(super) fn running(receipt: &Receipt) -> Vec<String> {
    use hack_runtime_core::project::execution::Condition;
    let mut services = receipt
        .readiness()
        .iter()
        .filter(|(_, condition)| **condition != Condition::Completed)
        .map(|(name, _)| name.to_owned())
        .collect::<Vec<_>>();
    services.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    services
}

fn extract(terminal: &Value, services: &[String]) -> Vec<Timeout> {
    let mut timeouts = Vec::new();
    for service in services {
        let Some(ms) = terminal[format!("container:{service}")]["kill_timeout_ms"].as_u64() else {
            continue;
        };
        timeouts.push(Timeout {
            service: service.clone(),
            wait_ms: ms,
        });
    }
    timeouts
}

pub(super) fn timeouts(home: &Path, run: &str, services: &[String]) -> Vec<Timeout> {
    for parent in ["native-graphs", "native-graph-archive"] {
        let path = home
            .join(".hack-local/run")
            .join(parent)
            .join(run)
            .join("state.json");
        let read = || {
            let bytes = settings::read_regular(&path, 1024 * 1024).ok()?;
            let state: Value = serde_json::from_slice(&bytes).ok()?;
            state.as_object()?;
            Some(extract(&state["terminal"], services))
        };
        if let Some(rows) = read() {
            return rows;
        }
    }
    Vec::new()
}

#[derive(Serialize)]
struct Services<'a> {
    started: &'a [String],
    completed: &'a [String],
    stopped: &'a [String],
    failed: &'a [String],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Report<'a> {
    action: &'static str,
    project: &'a str,
    branch: Option<&'a str>,
    compose_project: String,
    services: Services<'a>,
    #[serde(skip_serializing_if = "<[Timeout]>::is_empty")]
    kill_timeouts: &'a [Timeout],
    outcome: &'static str,
    duration_ms: u128,
}

pub(super) struct Stopped {
    pub services: Vec<String>,
    pub timeouts: Vec<Timeout>,
}

fn guidance(color: bool) -> String {
    let hint = "Handle SIGTERM / stop_signal (or use init: true / exec form) or set a shorter stop_grace_period / shutdown.grace.";
    if color {
        format!("\x1b[2m{hint}\x1b[0m")
    } else {
        hint.to_owned()
    }
}

use crate::output::duration;

impl Stop<'_> {
    pub(super) fn report(
        &self,
        project: &str,
        elapsed: Duration,
        stopped: Option<Stopped>,
    ) -> io::Result<ExitCode> {
        let outcome = if stopped.is_some() {
            "stopped"
        } else {
            if self.diagnostics {
                output::diagnostic(&format!("INFO: {NOTHING}"));
            } else {
                output::text(NOTHING)?;
            }
            "nothing_retained"
        };
        let Stopped { services, timeouts } = stopped.unwrap_or_else(|| Stopped {
            services: Vec::new(),
            timeouts: Vec::new(),
        });
        if self.json {
            output::result(Report {
                action: "down",
                project,
                branch: self.branch,
                compose_project: match self.branch {
                    Some(branch) => format!("{project}--{branch}"),
                    None => project.to_owned(),
                },
                services: Services {
                    started: &[],
                    completed: &[],
                    stopped: &services,
                    failed: &[],
                },
                kill_timeouts: &timeouts,
                outcome,
                duration_ms: (elapsed.as_micros() + 500) / 1000,
            })?;
        } else if outcome == "stopped" {
            let line = |warn: bool, name: &str, result: &str| {
                let (mark, role) = if warn { ("!", 33) } else { ("✓", 36) };
                if self.color {
                    output::text(&format!(
                        "\x1b[{role}m{mark}\x1b[0m {name}  \x1b[2;90m{result}\x1b[0m"
                    ))
                } else {
                    output::text(&format!("{mark} {name}  {result}"))
                }
            };
            line(
                false,
                "services",
                &format!(
                    "stopped · data retained · {}",
                    duration(elapsed.as_secs_f64())
                ),
            )?;
            if !timeouts.is_empty() {
                let summary = timeouts
                    .iter()
                    .map(|row| {
                        format!(
                            "{} ({})",
                            row.service,
                            duration(row.wait_ms as f64 / 1000.0)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                line(
                    true,
                    "kill timeout",
                    &format!("{summary} did not exit on its stop signal"),
                )?;
                output::text(&guidance(self.color))?;
            }
        }
        Ok(ExitCode::SUCCESS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_hints_follow_the_terminal_and_waits_round_like_the_cli() {
        let plain = guidance(false);
        assert!(!plain.contains('\x1b'));
        assert_eq!(guidance(true), format!("\x1b[2m{plain}\x1b[0m"));
        assert_eq!(duration(1.25), "1.3s");
        assert_eq!(duration(1.75), "1.8s");
        assert_eq!(duration(1.15), "1.1s");
        assert_eq!(duration(0.0), "0.0s");
    }

    #[test]
    fn timeouts_name_only_selected_services_with_observed_stop_waits() {
        let rows = extract(
            &serde_json::json!({
                "container:api": {"kill_timeout_ms":1500},
                "container:foreign":{"kill_timeout_ms":12},
                "container:db":{"kill_timeout_ms":-3},
                "volume:api":{"kill_timeout_ms":20}
            }),
            &["api".into(), "db".into(), "worker".into()],
        );
        assert_eq!(
            rows,
            [Timeout {
                service: "api".into(),
                wait_ms: 1500
            }]
        );
    }
}
