//! Interactive entry point. No compatibility handoff after displaying the
//! first prompt, and no workspace creation while the terminal is raw.
use super::{
    Mode, Mux, REMOVED, Workspace, config, error, literal, project_key, scope::Scope, start,
};
use crate::{cli::Invocation, output, project::registry, prompt, settings};
use serde_json::Value;
use std::{collections::HashSet, env, io, path::Path, process::ExitCode};

enum OptionRow<'a> {
    Session(&'a Workspace),
    Project(String, &'a Value),
}

fn short(path: &str, home: &str) -> String {
    let label = match path.strip_prefix(home).filter(|_| !home.is_empty()) {
        Some(p) => format!("~{p}"),
        None => path.to_owned(),
    };
    label
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

impl OptionRow<'_> {
    fn label(&self, home: &str) -> String {
        match self {
            Self::Session(s) => {
                let hint = if s.attached { "tmux attached" } else { "tmux" };
                if s.path.is_empty() {
                    format!("{}  {hint}", s.name)
                } else {
                    format!("{}  {hint} • {}", s.name, short(&s.path, home))
                }
            }
            Self::Project(name, row) => format!(
                "{name}  new • {}",
                short(row["repoRoot"].as_str().unwrap_or_default(), home)
            ),
        }
    }
}

enum Selection<'a> {
    Attach(&'a Workspace),
    Start(&'a str),
    Isolate(&'a Workspace, String),
}
fn select<'a>(
    mux: &Mux<'_>,
    rows: &'a [OptionRow<'a>],
    sessions: &[Workspace],
    home: &str,
) -> Result<Selection<'a>, prompt::Error> {
    let labels = rows.iter().map(|r| r.label(home)).collect::<Vec<_>>();
    let options = labels.iter().map(String::as_str).collect::<Vec<_>>();
    prompt::ask(mux.signal, |p| {
        let index = p.choose("Select workspace or project", &options, 0)?;
        match &rows[index] {
            OptionRow::Project(name, _) => Ok(Selection::Start(name)),
            OptionRow::Session(s) => {
                if s.attached {
                    let base = s.name.split("--").next().unwrap_or_default();
                    let next = start::next_name(base, sessions);
                    let choice = p.choose(
                        &format!("Workspace '{}' is attached elsewhere", s.name),
                        &[
                            "Attach  detaches other clients",
                            &format!("Create isolated  {next}"),
                        ],
                        0,
                    )?;
                    if choice == 1 {
                        return Ok(Selection::Isolate(s, next));
                    }
                }
                Ok(Selection::Attach(s))
            }
        }
    })
}

struct Picker<'a> {
    mux: &'a Mux<'a>,
    global: &'a Path,
    plain: bool,
    interactive: bool,
    home: String,
    registry: Value,
    mode: Mode,
}
impl Picker<'_> {
    fn show(self, cmd: &Invocation) -> io::Result<ExitCode> {
        let mux = self.mux;
        let sessions = if self.mode == Mode::Tmux {
            mux.sessions()?
        } else {
            Vec::new()
        };
        let mut rows = Vec::new();
        for state in [true, false] {
            rows.extend(
                sessions
                    .iter()
                    .filter(|s| s.attached == state)
                    .map(OptionRow::Session),
            );
        }
        let names = sessions
            .iter()
            .map(|s| s.name.as_str())
            .collect::<HashSet<_>>();
        for (project, name) in registry::entries(&self.registry) {
            if !names.contains(name.as_str()) {
                rows.push(OptionRow::Project(name, project));
            }
        }
        output::text("┌  Workspaces")?;
        if rows.is_empty() {
            output::text(
                "│\n▲  No workspaces or projects found. Run 'hack init' in a project first.\n│\n└  \n\n",
            )?;
            return Ok(ExitCode::FAILURE);
        }
        if !self.interactive {
            return output::failure(
                false,
                "E_INTERACTIVE_REQUIRED",
                "Interactive input required: the workspace picker needs a selection. Non-interactive run detected (no TTY, HACK_NO_INTERACTIVE, or --no-interactive). Run `hack session list` to see workspaces and `hack session attach <name>` to attach to one.",
            );
        }
        let picked = match select(mux, &rows, &sessions, &self.home) {
            Ok(s) => s,
            Err(prompt::Error::Canceled) => {
                output::text("└  Cancelled\n\n")?;
                return Ok(ExitCode::SUCCESS);
            }
            Err(_) => return error(false, "Could not read workspace selection."),
        };
        if registry::read(&self.global.with_file_name("projects.json")).as_ref()
            != Some(&self.registry)
            || config::select(&env::current_dir()?, self.global) != Some(self.mode)
            || self.mode == Mode::Tmux && mux.sessions()? != sessions
        {
            return error(
                false,
                "Workspace inputs changed. Select the workspace again.",
            );
        }
        let (project, name, scope, path) = match picked {
            Selection::Attach(s) if literal(&s.name) => return mux.attach(&s.actual),
            Selection::Start(name) => (name, name.to_owned(), Some(Scope::default()), None),
            Selection::Isolate(s, name) if literal(&s.name) => (
                project_key(&s.name),
                name,
                Scope::inferred(&s.name),
                Some(s.path.as_str()),
            ),
            _ => return error(false, "Invalid selection"),
        };
        if !literal(&name) {
            return error(false, "Invalid workspace name.");
        }
        let Some(scope) = scope else {
            return error(false, "Invalid workspace environment.");
        };
        if let Err(msg) = scope.valid() {
            return error(false, msg);
        }
        start::Picked {
            registry: &self.registry,
            global: self.global,
            plain: self.plain,
            project,
            path,
            name,
            scope,
        }
        .create(cmd, mux)
        .unwrap_or_else(|| {
            error(
                false,
                "Could not confirm the workspace environment. Nothing was created.",
            )
        })
    }
}

pub(super) fn run(
    cmd: &Invocation,
    mux: &Mux<'_>,
    global: &Path,
    plain: bool,
) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["no-interactive"]) {
        return None;
    }
    let mode = config::select(&env::current_dir().ok()?, global)?;
    match mode {
        Mode::Removed => return Some(error(false, REMOVED)),
        Mode::Conflict => return Some(crate::inputs::conflict(false)),
        Mode::Native => return Some(crate::inputs::legacy_only(false)),
        _ => {}
    }
    Some(
        Picker {
            mux,
            global,
            plain,
            mode,
            home: settings::var("HOME")?,
            interactive: prompt::available(cmd)?,
            registry: registry::read(&global.with_file_name("projects.json"))?,
        }
        .show(cmd),
    )
}
