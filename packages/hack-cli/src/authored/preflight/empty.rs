//! Resolve saved Compose operations before contacting the engine. Empty and
//! interrupted state produce a terminal response. A supported generation
//! takes its read lease before probing the engine or starting a process.
use super::*;
use crate::saved::compose::{Snapshot, State};

use crate::compose::authored::{Start, StartIssue, hooks, inspect};
enum Reply {
    Start(Option<Box<Start>>),
    Detailed(&'static str, String, Value),
    Generation,
    NoData(Option<String>),
    Before(String),
    HookPending,
    Failure(&'static str, String),
}

pub(super) struct Answer {
    snapshot: Snapshot,
    reply: Reply,
}

impl Answer {
    pub(super) fn start(&mut self) -> Option<(Box<Start>, &Snapshot)> {
        if let Reply::Start(start) = &mut self.reply {
            Some((start.take()?, &self.snapshot))
        } else {
            None
        }
    }
    pub(super) fn generation(&self) -> Option<&Snapshot> {
        matches!(self.reply, Reply::Generation).then_some(&self.snapshot)
    }
    pub(super) fn code(&self) -> Option<&'static str> {
        match &self.reply {
            Reply::HookPending => Some("E_LIFECYCLE_FAILED"),
            Reply::Detailed(code, ..) | Reply::Failure(code, _) => Some(*code),
            Reply::Start(_) | Reply::NoData(_) | Reply::Before(_) | Reply::Generation => None,
        }
    }

    pub(super) fn current(
        &self,
        project: &Project,
        cmd: &Invocation,
        signal: &AtomicUsize,
    ) -> bool {
        inspect(project, cmd, signal).is_some_and(|next| {
            if cmd.path == "ps" {
                self.snapshot.status_matches(next)
            } else {
                self.snapshot == next
            }
        })
    }

    pub(super) fn show(
        &self,
        cmd: &Invocation,
        project: &Project,
        file: &Authored,
        signal: &AtomicUsize,
    ) -> io::Result<ExitCode> {
        let json = cmd.flag("json");
        match &self.reply {
            Reply::HookPending => return hooks::blocked(cmd, hooks::PENDING),
            Reply::Start(_) => return changed(cmd),
            Reply::Generation => {
                let State::Generation(generation) = &self.snapshot.state else {
                    return changed(cmd);
                };
                return crate::compose::authored::run(cmd, generation, signal, || {
                    project.unchanged() && file.unchanged() && self.current(project, cmd, signal)
                });
            }
            Reply::Failure(code, message) => return output::failure(json, code, message),
            Reply::Detailed(code, message, detail) => {
                return output::with_detail(json, code, message, detail);
            }
            Reply::NoData(project) if json => output::result(serde_json::json!({
                "status":"not_started","composeProject":project,
                "dataRetained":false,"removedVolumes":[],"absentVolumes":[]
            }))?,
            Reply::Before(project) if json => output::result(serde_json::json!({
                "composeProject":project,"stopped":true,"pending":true,
                "beforeHooksPending":true,"hostHookPhase":"before","services":[]
            }))?,
            Reply::NoData(_) => output::diagnostic(
                "This project has not been started here; it has no data to remove.",
            ),
            Reply::Before(_) => output::diagnostic(
                "native before-hook completion is uncertain · recovery unavailable",
            ),
        }
        Ok(ExitCode::SUCCESS)
    }
}

fn missing(cmd: &Invocation, exe: &Path, project: &Project, signal: &AtomicUsize) -> Option<Reply> {
    if std::env::var_os("HACK_CONFIG_COMPILER_BINARY").is_some() {
        return None;
    }
    let launcher = launcher::display_name(exe)?;
    let mut up = format!("{launcher} up");
    if let Some(branch) = cmd.value("branch") {
        up.push_str(" --branch ");
        up.push_str(&launcher::quote(branch));
    }
    let mut detail = serde_json::json!({"reason":"not_started"});
    let start = "Nothing is running: this project has not been started on the Compose backend";
    let message = if let Some((lines, diagnostics)) =
        config::start_diagnostics(project, &launcher, signal)
    {
        detail["diagnostics"] = diagnostics;
        format!(
            "{start}, and its project file does not validate:\n{lines}\nFix the file, check it with {launcher} config validate, then run {up}."
        )
    } else {
        format!("{start}. Run {up} to start it.")
    };

    Some(Reply::Detailed("E_PROJECT_NOT_FOUND", message, detail))
}

pub(super) fn check(
    cmd: &Invocation,
    exe: &Path,
    project: &Project,
    signal: &AtomicUsize,
) -> Option<Decision> {
    if !matches!(
        cmd.path.as_str(),
        "up" | "restart" | "run" | "down" | "exec" | "logs" | "ps"
    ) {
        return None;
    }
    let remove = cmd.flag("remove-data");
    if remove && cmd.flag("json") && !cmd.flag("yes") {
        return Some(Decision::Confirm);
    }
    if cmd.value("branch").is_some_and(|branch| {
        branch.is_empty() || branch.len() > 256 || branch.chars().any(char::is_control)
    }) {
        return None;
    }

    let snapshot = inspect(project, cmd, signal)?;
    let failure = |code, message: &str| {
        let suffix = if remove {
            " --remove-data removed nothing: data is removed only after a confirmed stop."
        } else {
            ""
        };
        Reply::Failure(code, format!("{message}{suffix}"))
    };
    let reply = match &snapshot.state {
        _ if matches!(cmd.path.as_str(), "up" | "restart" | "run") => {
            if let Some(plan) = Start::prepare(
                cmd,
                project,
                signal,
                &snapshot,
                launcher::display_name(exe)?,
            ) {
                match plan {
                    Ok(plan) => Reply::Start(Some(Box::new(plan))),
                    Err(StartIssue::Invalid(message)) => failure("E_CONFIG_INVALID", message),
                    Err(StartIssue::Before) => Reply::HookPending,
                    Err(StartIssue::Unsupported(message)) => failure(UNSUPPORTED, message),
                    Err(StartIssue::Render(issue)) => {
                        let (message, detail) = issue.describe();
                        Reply::Detailed(UNSUPPORTED, message, detail)
                    }
                    Err(StartIssue::Readiness(issue)) => {
                        let (message, detail) = issue.refusal(&launcher::display_name(exe)?);
                        Reply::Detailed(UNSUPPORTED, message, detail)
                    }
                }
            } else if let Some((message, detail)) =
                config::command_diagnostics(cmd, project, &launcher::display_name(exe)?, signal)
            {
                Reply::Detailed("E_CONFIG_INVALID", message, detail)
            } else if matches!(&snapshot.state,State::Generation(g) if g.pending.is_some()) {
                failure(
                    "E_CONFIG_INVALID",
                    "Native Compose operation has an uncertain outcome; inspect the saved generation or explicitly stop its owned resources before retrying.",
                )
            } else {
                return None;
            }
        }
        State::Generation(g) if cmd.path == "down" && g.volumes.pending => failure(
            "E_CONFIG_INVALID",
            "Native Compose operation has an uncertain outcome; inspect the saved generation or explicitly stop its owned resources before retrying.",
        ),
        State::Generation(g)
            if g.hook.is_some()
                && !g.current
                && (cmd.path == "exec" || cmd.path == "down" && !cmd.flag("recover")) =>
        {
            failure(
                "E_LIFECYCLE_FAILED",
                "Native host hook completion is uncertain; no saved engine generation is available. Hook recovery is not supported in this slice. Values omitted.",
            )
        }
        State::Generation(g) if g.hook.is_some() && cmd.path == "exec" => Reply::HookPending,
        State::Generation(g) if cmd.path == "exec" && g.pending.is_some() => failure(
            "E_RECOVERY_REQUIRED",
            "A Compose operation is pending. Select the original Docker engine. For the same project and branch, check hack ps --json and use hack down --recover to stop the pending operation.",
        ),
        State::Generation(g) if cmd.path == "exec" && g.stopped => failure(
            "E_CONFIG_INVALID",
            "Native Compose state is unsafe or changed; values omitted. Inspect owned state before recovery.",
        ),
        State::Generation(_) => {
            crate::compose::authored::accepts(cmd)?;
            Reply::Generation
        }
        State::InvalidRouting => failure(
            "E_CONFIG_INVALID",
            "Native Compose routing admission or verification failed; routing claims and owned state are preserved as required. Values omitted.",
        ),
        State::MissingReceipt if remove => Reply::NoData(None),
        State::MissingReceipt | State::Invalid => failure(
            "E_CONFIG_INVALID",
            "Native Compose state is unsafe or changed; values omitted. Inspect owned state before recovery.",
        ),
        State::Vacant {
            before: true,
            project,
        } if cmd.path == "ps" => Reply::Before(project.clone()),
        State::Vacant { before: true, .. } => failure(
            "E_LIFECYCLE_FAILED",
            "Native host hook completion is uncertain; no saved engine generation is available. Hook recovery is not supported in this slice. Values omitted.",
        ),
        State::Vacant {
            before: false,
            project,
        } if remove => Reply::NoData(Some(project.clone())),
        State::Absent if remove => Reply::NoData(None),
        State::Absent | State::Vacant { before: false, .. } => missing(cmd, exe, project, signal)?,
    };
    Some(Decision::Saved(Box::new(Answer { snapshot, reply })))
}

pub(super) fn changed(cmd: &Invocation) -> io::Result<ExitCode> {
    output::failure(
        cmd.flag("json"),
        "E_LIFECYCLE_FAILED",
        "The project changed while checking its saved start. No data was removed. Check hack ps before trying again.",
    )
}
