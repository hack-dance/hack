use super::Status;
use crate::{
    authored::timings::Published, cli::Invocation, native::direct::state::Stopped, output,
    routes::Ready,
};
use serde_json::json;
use std::{io, process::ExitCode, sync::atomic::AtomicUsize, time::Instant};

const NO_HTTPS: &str = "Native HTTPS is not configured for these routes.";

pub(in crate::native::direct) struct LifecycleReport<'a> {
    pub cmd: &'a Invocation,
    pub project: &'a str,
    pub initial_restart: bool,
    pub branch: Option<&'a str>,
    pub since: Instant,
    pub signal: &'a AtomicUsize,
}

impl LifecycleReport<'_> {
    fn timeline(&self, output: &Published) {
        if let Some(lines) = &output.timeline {
            let _ = output::stream::line(io::stderr(), lines, self.signal);
        }
    }
    pub fn ready(
        &self,
        status: &Status,
        timings: &Published,
        https: Option<u16>,
    ) -> io::Result<ExitCode> {
        let mut endpoints: Vec<String> = Vec::new();
        if let Some(port) = https {
            let suffix = if port == 443 {
                String::new()
            } else {
                format!(":{port}")
            };
            endpoints.extend(
                status
                    .routes
                    .iter()
                    .map(|route| format!("https://{}{suffix}", route.hostname)),
            );
        }
        endpoints.extend(
            status
                .forwards
                .iter()
                .filter(|p| p.published)
                .map(|p| format!("127.0.0.1:{}", p.host_port)),
        );
        let address = endpoints.first().map(String::as_str);
        let unserved = https.is_none() && !status.routes.is_empty();
        let mut completed = status.completed.clone();
        let mut started: Vec<_> = status
            .services
            .iter()
            .filter(|s| !completed.contains(s))
            .collect();
        started.sort();
        completed.sort();
        let routes: Vec<_> = endpoints
            .iter()
            .filter_map(|value| {
                let url = if value.starts_with("https://") {
                    value.clone()
                } else {
                    format!("http://{value}")
                };
                Ready::native(&url, !started.is_empty(), self.signal)
            })
            .collect();
        let restart = self.cmd.path == "restart" && !self.initial_restart;
        let duration = self.since.elapsed();
        let project = self.project;
        if self.cmd.flag("json") {
            let mut result = json!({
                "action":self.cmd.path,"project":project,"branch":self.branch,
                "composeProject":self.branch.map_or_else(||project.to_string(),|b|format!("{project}--{b}")),
                "services":{"started":started,"completed":completed,"warming":[],"stopped":[],"failed":[]},
                "readiness":"ready","durationMs":duration.as_millis() as u64,
            });
            if let Some(records) = timings.records.as_ref() {
                result["timings"] = json!(records);
            }
            if !routes.is_empty() {
                result["routes"] = json!(routes);
            }
            if unserved {
                result["warnings"] = json!([NO_HTTPS]);
            }
            if restart {
                result["restart"] = json!("in-place");
            }
            output::result(result)?;
        } else {
            if self.initial_restart {
                output::diagnostic(
                    "Nothing is running for this project, so there is nothing to stop. Starting it.",
                );
            }
            let lines: String = routes.iter().map(Ready::lines).collect();
            if unserved {
                output::diagnostic(NO_HTTPS);
            }
            if restart {
                let prefix = address.map_or_else(String::new, |a| format!("{a}  "));
                output::text(&format!(
                    "{prefix}Project restarted in place and is ready. Use hack ps, hack logs SERVICE --no-follow, and hack down.{lines}"
                ))?;
            } else {
                output::text(&format!(
                    "{}  up in {} · native{lines}",
                    address.unwrap_or("no address"),
                    output::duration(duration.as_secs_f64())
                ))?;
            }
        }
        self.timeline(timings);
        Ok(ExitCode::SUCCESS)
    }

    pub fn stopped(&self, stopped: &Stopped, timings: &Published) -> io::Result<ExitCode> {
        if stopped.graceful == Some(false) {
            output::diagnostic(
                "The direct VM stopped without confirming a graceful exit. Its data directories were retained.",
            );
        }
        output::text(&stopped.summary(self.cmd.flag("json"), self.since.elapsed().as_secs_f64()))?;
        self.timeline(timings);
        Ok(ExitCode::SUCCESS)
    }
}

impl Stopped {
    pub(in crate::native::direct) fn summary(&self, json: bool, elapsed: f64) -> String {
        if json {
            let mut value = match &self.run {
                Some(run) => {
                    json!({"backend":"native","status":"stopped","run":run,"dataPreserved":true})
                }
                None => json!({"backend":"native","status":"not_started","dataPreserved":true}),
            };
            if !self.kill_timeouts.is_empty() {
                value["killTimeouts"] = json!(self.kill_timeouts);
            }
            return value.to_string();
        }
        let duration = output::duration(elapsed);
        if self.run.is_none() {
            return format!("✓ nothing changed  {duration}");
        }
        let mut text = format!("✓ services  stopped · data retained · {duration}");
        if !self.kill_timeouts.is_empty() {
            let summary = self
                .kill_timeouts
                .iter()
                .map(|row| {
                    let delay = output::duration(row.wait_ms as f64 / 1000.0);
                    format!("{} ({delay})", row.service)
                })
                .collect::<Vec<_>>()
                .join(", ");
            text.push_str(&format!("\n! kill timeout  {summary} did not exit on its stop signal\nHandle SIGTERM / stop_signal (or use init: true / exec form) or set a shorter stop_grace_period / shutdown.grace."));
        }
        text
    }
}
