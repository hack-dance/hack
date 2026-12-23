use super::*;
use hack_runtime_core::project::execution::Condition;
use std::collections::BTreeMap;

use crate::native::PREVIEW_NOTICE as BETA;
pub(super) const INCOMPLETE: &str = "E_STARTUP_INCOMPLETE";

#[derive(Serialize, Default, Debug, PartialEq)]
pub(super) struct Services {
    started: Vec<String>,
    completed: Vec<String>,
    warming: Vec<String>,
    stopped: Vec<String>,
    failed: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Running {
    action: &'static str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    already_running: bool,
    project: String,
    branch: Option<String>,
    compose_project: String,
    services: Services,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    routes: Vec<crate::routes::Ready>,
    readiness: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) timings: Option<Vec<timings::Record>>,
    duration_ms: u64,
}

pub(super) enum Answer {
    Attached {
        owner: fresh::Attachment,
        restart: Option<bool>,
    },
    Text(String),
    Json(Box<Running>),
    Blocked {
        code: &'static str,
        display: String,
    },
    Refused {
        code: &'static str,
        message: String,
        detail: Option<refusal::Detail>,
    },
}
impl Answer {
    pub fn error(&self) -> Option<&'static str> {
        match self {
            Self::Refused { code, .. } | Self::Blocked { code, .. } => Some(code),
            _ => None,
        }
    }
    pub fn print(
        self,
        doc: &Value,
        signal: &AtomicUsize,
        published: timings::Published,
    ) -> io::Result<ExitCode> {
        let warnings = self.warnings(doc, host_timeout());
        let failed = self.error().is_some();
        let extras = || -> io::Result<ExitCode> {
            if !warnings.is_empty() {
                let status = output::stream::line(io::stderr(), &warnings, signal)?;
                if status != ExitCode::SUCCESS {
                    return Ok(status);
                }
            }
            if let Some(line) = &published.timeline {
                let _ = output::stream::line(io::stderr(), line, signal);
            }
            Ok(interrupted_exit(signal).unwrap_or(ExitCode::SUCCESS))
        };
        if matches!(
            &self,
            Self::Text(_) | Self::Attached { .. } | Self::Blocked { .. }
        ) {
            let notice = if diagnostic_info() {
                output::stream::line(io::stderr(), &format!("INFO: {BETA}"), signal)?
            } else {
                output::stream::line(io::stdout(), BETA, signal)?
            };
            if notice != ExitCode::SUCCESS {
                return Ok(notice);
            }
        }
        // The timing scope closes before the outer CLI renders a thrown
        // refusal. A successful repeat prints its result first.
        if failed {
            let status = extras()?;
            if status != ExitCode::SUCCESS {
                return Ok(status);
            }
        }
        let status = match self {
            Self::Attached { owner, restart } => {
                let status = extras()?;
                if status != ExitCode::SUCCESS {
                    return Ok(status);
                }
                if let Some(stopped) = restart {
                    info(if stopped {
                        "Selected native project stopped; persistent data is retained. Starting a fresh foreground generation."
                    } else {
                        "Nothing is running for this project, so there is nothing to stop. Starting it."
                    })?;
                }
                info("Project is ready. Press Ctrl-C to stop.")?;
                return owner.wait(signal);
            }
            Self::Text(line) => output::stream::line(io::stdout(), &line, signal),
            Self::Blocked { display, .. } => {
                let status = output::stream::line(io::stderr(), &display, signal)?;
                Ok(if status == ExitCode::SUCCESS {
                    ExitCode::FAILURE
                } else {
                    status
                })
            }
            Self::Json(mut data) => {
                data.timings = published.records;
                output::stream::result(data, signal)
            }
            Self::Refused {
                code,
                message,
                detail,
            } => output::stream::failure(code, &message, detail, signal),
        }?;
        if status == ExitCode::SUCCESS && !failed {
            return extras();
        }
        Ok(status)
    }

    pub(super) fn warnings(&self, doc: &Value, host_timeout: bool) -> String {
        let prefix = match self {
            Self::Text(_)
            | Self::Attached { .. }
            | Self::Blocked {
                code: refusal::INVALID,
                ..
            } => "WARN: ",
            Self::Json(_)
            | Self::Refused {
                code: refusal::INVALID,
                ..
            } => "",
            Self::Blocked { .. } | Self::Refused { .. } => return String::new(),
        };
        config::settings_notes(doc, Engine::Native, host_timeout)
            .into_iter()
            .map(|line| format!("{prefix}{line}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Observed {
    Running(Services),
    Partial(Vec<String>),
    Mismatch,
}

/// A job succeeds only on exit zero. A service with a health goal cannot
/// satisfy it merely by running. Neither rule uses historical status.
pub(super) fn classify(
    status: &Status,
    goals: &BTreeMap<String, Condition>,
    matches: bool,
) -> Option<Observed> {
    if status.status != "observed"
        || status.phase.as_deref() != Some("ready-observed")
        || status.items.is_empty()
    {
        return None;
    }
    if !matches {
        return Some(Observed::Mismatch);
    }
    let mut services = Services::default();
    let mut down = vec![];
    for row in &status.items {
        match (goals.get(&row.service)?, row.state, row.health.as_deref()) {
            (Condition::Completed, "exited", _) if row.exit_code == Some(0) => {
                services.completed.push(row.service.clone())
            }
            (Condition::Started, "running", None | Some("none" | "healthy"))
            | (Condition::Healthy, "running", Some("healthy")) => {
                services.started.push(row.service.clone())
            }
            _ => down.push(row.service.clone()),
        }
    }
    // The authenticated snapshot iterates a BTreeMap of ASCII service names.
    Some(if down.is_empty() {
        Observed::Running(services)
    } else {
        Observed::Partial(down)
    })
}

fn command(cmd: &Invocation, action: &str) -> String {
    let mut words = vec!["hack".to_owned(), action.to_owned()];
    for flag in ["path", "project", "branch"] {
        if let Some(value) = cmd.value(flag) {
            let target = if flag == "project" {
                // A hint without its project could act on an unrelated cwd.
                crate::project::selector(value).unwrap_or_else(|_| "<project>".to_owned())
            } else {
                value.to_owned()
            };
            words.extend([format!("--{flag}"), launcher::quote(&target)]);
        }
    }
    words.join(" ")
}

impl Observed {
    pub(super) fn report(
        self,
        cmd: &Invocation,
        project: &str,
        start: Instant,
        exe: &Path,
    ) -> Option<Answer> {
        let json = cmd.flag("json");
        let restart = command(cmd, "restart");
        let message = match self {
            Self::Running(services) => {
                if !json {
                    return Some(Answer::Text(format!(
                        "Project is already running. Configuration changes were not applied; run {restart} to apply edits."
                    )));
                }
                let branch = cmd.value("branch");
                let compose_project =
                    branch.map_or_else(|| project.to_owned(), |b| format!("{project}--{b}"));
                return Some(Answer::Json(Box::new(Running {
                    action: "up",
                    already_running: true,
                    project: project.to_owned(),
                    branch: branch.map(str::to_owned),
                    compose_project,
                    services,
                    routes: vec![],
                    readiness: "ready",
                    timings: None,
                    duration_ms: start.elapsed().as_millis() as u64,
                })));
            }
            Self::Mismatch if !json => return refusal::selection(cmd, exe, None),
            Self::Partial(down) if !json => return refusal::selection(cmd, exe, Some(&down)),
            Self::Mismatch => format!(
                "Native project is already running with a different or unknown environment/profile selection. Stop it with {}, then rerun this up command. Nothing was started or stopped.",
                command(cmd, "down")
            ),
            Self::Partial(down) => format!(
                "Native project is already running, but these services have not reached their required state: {}. To start them again, run {restart}. Nothing was started or stopped.",
                down.join(", ")
            ),
        };
        Some(Answer::Refused {
            code: INCOMPLETE,
            message,
            detail: None,
        })
    }
}

pub(super) fn started(
    cmd: &Invocation,
    project: &str,
    start: Instant,
    receipt: &Receipt,
    address: Option<&str>,
    signal: &AtomicUsize,
) -> Answer {
    let restart = cmd.path == "restart";
    let duration_ms = start.elapsed().as_millis() as u64;
    let branch = cmd.value("branch");
    let mut services = Services::default();
    for (name, goal) in receipt.readiness() {
        if matches!(goal, Condition::Completed) {
            services.completed.push(name.clone());
        } else {
            services.started.push(name.clone());
        }
    }
    let route = address
        .and_then(|url| crate::routes::Ready::native(url, !services.started.is_empty(), signal));
    if !cmd.flag("json") {
        let lines = route.as_ref().map_or_else(String::new, |r| r.lines());
        if restart {
            let prefix = address.map(|url| format!("{url}  ")).unwrap_or_default();
            return Answer::Text(format!(
                "{prefix}Project restarted and is ready. Use hack ps, hack logs SERVICE --no-follow, and hack down.{lines}"
            ));
        }
        return Answer::Text(format!(
            "{}  up in {} · native{lines}",
            address.unwrap_or("no address"),
            output::duration(duration_ms as f64 / 1000.)
        ));
    }
    Answer::Json(Box::new(Running {
        routes: route.into_iter().collect(),
        action: if restart { "restart" } else { "up" },
        already_running: false,
        project: project.into(),
        branch: branch.map(str::to_owned),
        compose_project: branch.map_or_else(|| project.into(), |b| format!("{project}--{b}")),
        services,
        readiness: "ready",
        timings: None,
        duration_ms,
    }))
}

pub(super) fn unconfirmed(cmd: &Invocation) -> Answer {
    let code = "E_LIFECYCLE_FAILED";
    let message = format!(
        "Native project {} could not be confirmed. Run {} to inspect the selected run before retrying. No request was replayed.",
        if cmd.path == "restart" {
            "restart"
        } else {
            "startup"
        },
        command(cmd, "ps")
    );
    if cmd.flag("json") {
        Answer::Refused {
            code,
            message,
            detail: None,
        }
    } else {
        Answer::Blocked {
            code,
            display: format!("ERROR: {code}: {message}"),
        }
    }
}

pub(super) fn unavailable(cmd: &Invocation, message: String) -> Answer {
    let code = "E_ENV_SOURCE_UNAVAILABLE";
    if cmd.flag("json") {
        Answer::Refused {
            code,
            message,
            detail: None,
        }
    } else {
        Answer::Blocked {
            code,
            display: format!("ERROR: {code}: {message}"),
        }
    }
}
