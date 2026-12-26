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
        // The reviewed names are sorted. A new alias may sort ahead of
        // the existing primary, but must not become the startup address.
        let primary = status
            .routes
            .iter()
            .position(|r| !r.hostname.ends_with(".localhost"));
        let address = https
            .and(primary)
            .and_then(|i| endpoints.get(i))
            .or_else(|| endpoints.first())
            .map(String::as_str);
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
        if self.cmd.flag("json") {
            let value = match &stopped.run {
                Some(run) => {
                    json!({"backend":"native","status":"stopped","run":run,"dataPreserved":true})
                }
                None => json!({"backend":"native","status":"not_started","dataPreserved":true}),
            };
            output::text(&value.to_string())?;
        } else {
            let duration = output::duration(self.since.elapsed().as_secs_f64());
            if stopped.run.is_none() {
                output::text(&format!("✓ nothing changed  {duration}"))?;
            } else {
                output::text(&format!("✓ services  stopped · data retained · {duration}"))?;
            }
        }
        self.timeline(timings);
        Ok(ExitCode::SUCCESS)
    }
}
