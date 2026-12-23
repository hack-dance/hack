//! A workspace is selected by its exact name on the configured server.
//! Do all compatibility decisions before the first tmux client is launched.
pub(crate) mod config;
pub(crate) mod delivery;
mod exec;
pub(crate) mod mux;
pub(crate) use mux::logical_name;
mod picker;
mod scope;
mod start;
mod stream;

use crate::{cli::Invocation, output, process::QuitSignals, project::registry, settings};
use config::Mode;
use mux::{Mux, Workspace};
use std::{collections::HashSet, env, io, process::ExitCode, sync::atomic::Ordering};

pub(crate) const REMOVED: &str = "sessions.mux=zellij was removed in v5. Install tmux, then unset sessions.mux (and HACK_SESSIONS_MUX) or set it to tmux.";

fn error(json: bool, message: &str) -> io::Result<ExitCode> {
    if json {
        return output::failure(true, "E_UNEXPECTED", message);
    }
    output::diagnostic(&format!("ERROR: {message}"));
    Ok(ExitCode::FAILURE)
}

fn conflict() -> io::Result<ExitCode> {
    output::diagnostic("Cannot combine --json with --pretty.");
    Ok(ExitCode::FAILURE)
}

fn notice(plain: bool, level: &str, message: &str) -> io::Result<ExitCode> {
    if plain {
        output::diagnostic(&format!("{level}: {message}"));
    } else {
        output::text(message)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn project_key(name: &str) -> &str {
    let base = settings::trim(name).split("--").next().unwrap_or_default();
    base.split([':', '.']).next().unwrap_or_default()
}

fn table(sessions: &[Workspace], projects: &HashSet<String>) -> String {
    let mut rows = vec![["Workspace", "Project", "Backend", "Status"]];
    rows.extend(sessions.iter().map(|s| {
        let project = [s.name.as_str(), project_key(&s.name)]
            .into_iter()
            .find(|n| projects.contains(*n))
            .unwrap_or("-");
        [
            s.name.as_str(),
            project,
            "tmux",
            if s.attached { "attached" } else { "detached" },
        ]
    }));
    // The session list has always padded by UTF-16 units, including for
    // names outside ASCII. Leave a gap even for the longest workspace ID.
    let mut widths = [20, 20, 10, 0];
    for row in &rows {
        for (n, w) in widths.iter_mut().take(3).enumerate() {
            *w = (*w).max(row[n].encode_utf16().count() + 2);
        }
    }
    let mut lines = Vec::with_capacity(rows.len() + 1);
    let mut width = 60;
    for row in rows {
        let mut line = String::new();
        for (column, limit) in row.into_iter().zip(widths) {
            line.push_str(column);
            line.extend(std::iter::repeat_n(
                ' ',
                limit.saturating_sub(column.encode_utf16().count()),
            ));
        }
        width = width.max(line.encode_utf16().count());
        lines.push(line);
    }
    lines.insert(1, "-".repeat(width));
    lines.join("\n")
}

fn literal(name: &str) -> bool {
    !name.is_empty()
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, ':' | ';' | '\\'))
}

enum Action<'a> {
    List(HashSet<String>),
    Stop,
    Attach,
    Inspect(stream::Request<'a>),
    Exec(exec::Request<'a>),
}

struct Session<'a> {
    action: Action<'a>,
    name: &'a str,
    json: bool,
    plain: bool,
}

impl Session<'_> {
    fn perform(&self, mux: &Mux<'_>, enabled: bool) -> io::Result<ExitCode> {
        let sessions = if enabled { mux.sessions()? } else { Vec::new() };
        if let Action::List(projects) = &self.action {
            if sessions.is_empty() {
                return notice(self.plain, "INFO", "No active workspaces");
            }
            output::text(&table(&sessions, projects))?;
            return Ok(ExitCode::SUCCESS);
        }
        let name = self.name;
        let Some(workspace) = sessions.iter().find(|s| s.name == name) else {
            return error(false, &format!("Workspace not found: {name}"));
        };
        let target = format!("={}", workspace.actual);
        match &self.action {
            Action::List(_) => unreachable!(),
            Action::Inspect(request) => request.run(mux, workspace, self.json),
            Action::Exec(req) => req.run(mux, workspace, &target, self.plain),
            Action::Stop => {
                let result =
                    mux.request(&["kill-session", "-t", &mux::exact(&workspace.actual)])?;
                if result.status.success() {
                    notice(self.plain, "SUCCESS", &format!("Stopped workspace: {name}"))
                } else {
                    error(false, &format!("Failed to stop workspace: {name}"))
                }
            }
            Action::Attach => mux.attach(&workspace.actual),
        }
    }
}

fn existing(
    cmd: &Invocation,
    mux: &Mux<'_>,
    global: &std::path::Path,
    plain: bool,
) -> Option<io::Result<ExitCode>> {
    let json = cmd.flag("json");
    if !cmd.only(&[
        "@workspace",
        "@command",
        "env",
        "service",
        "json",
        "pretty",
        "lines",
        "target",
        "interval-ms",
        "max-ms",
        "no-interactive",
    ]) {
        return None;
    }
    let name = cmd.value("@workspace").unwrap_or_default();
    if cmd.path != "session list" && !literal(name) {
        return None;
    }
    let action = match cmd.path.as_str() {
        "session list" => {
            let data = registry::read(&global.with_file_name("projects.json"))?;
            Action::List(registry::entries(&data).map(|(_, name)| name).collect())
        }
        "session exec" => Action::Exec(exec::Request::read(cmd, mux, global, name)?),
        "session stop" => Action::Stop,
        "session attach" => Action::Attach,
        "session panes" if json && cmd.flag("pretty") => return Some(conflict()),
        "session panes" | "session capture" | "session tail" => {
            Action::Inspect(stream::Request::parse(cmd)?)
        }
        _ => return None,
    };
    let enabled = match config::select(&env::current_dir().ok()?, global)? {
        Mode::Tmux => true,
        Mode::Disabled => false,
        Mode::Removed => return Some(error(json, REMOVED)),
        Mode::Conflict => return Some(crate::inputs::conflict(json)),
        Mode::Native => return Some(crate::inputs::legacy_only(json)),
    };
    let op = Session {
        action,
        name,
        json,
        plain,
    };
    Some(op.perform(mux, enabled))
}

pub fn run(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    let json = cmd.flag("json");
    let home = match settings::activated_cli_home() {
        Ok(home) => home,
        Err(message) => return Some(output::failure(json, "E_CONFIG_INVALID", message)),
    };
    let global = match &home {
        None => settings::config_path()?,
        Some(dir) => dir.join("hack.config.json"),
    };
    let plain = matches!(
        settings::var("HACK_LOGGER")?.to_ascii_lowercase().as_str(),
        "plain" | "console"
    );
    let signals = QuitSignals::listen().ok()?;
    let mux = Mux::new(home, &signals.status)?;
    let result = if cmd.path == "session" {
        picker::run(cmd, &mux, &global, plain)
    } else if cmd.path == "session start" {
        start::run(cmd, &mux, &global, plain)
    } else {
        existing(cmd, &mux, &global, plain)
    };
    let signal = signals.status.load(Ordering::Relaxed);
    if signal != 0 {
        return Some(Ok(ExitCode::from(128 + signal as u8)));
    }
    Some(match result? {
        Err(e) if e.kind() == io::ErrorKind::TimedOut => error(json, &e.to_string()),
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => error(
            json,
            "Could not complete the tmux request. Its outcome is unknown.",
        ),
        other => other,
    })
}
