//! Explicit opt-in only. Once setup starts, no second executable may repeat it.
mod codex;
mod mcp;
mod migrate;
pub(crate) use migrate::upgrade_files;
pub(super) mod ownership;
mod tmux;

use crate::{
    cli::Invocation,
    inputs::{self, update::Update},
    output,
    process::{self, QuitSignals},
    saved::Directory,
    settings,
};
use std::{
    ffi::CString,
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicUsize,
};

type Status = io::Result<ExitCode>;

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Install,
    Check,
    Remove,
}

pub(super) fn run(cmd: &Invocation) -> Option<Status> {
    match cmd.path.as_str() {
        "setup migrate" => return migrate::execute(cmd),
        "setup cursor" | "setup claude" | "setup agents" | "setup sync" => {
            return Some(retired(cmd));
        }
        "mcp install"
            if ["docs", "agents-md", "claude-md"]
                .iter()
                .any(|option| cmd.flag(option)) =>
        {
            return Some(retired(cmd));
        }
        "setup tmux" | "setup codex" | "mcp install" | "mcp print" | "setup mcp" => (),
        _ => return None,
    }
    let action = match (cmd.flag("check"), cmd.flag("remove")) {
        (true, true) => {
            return Some(output::usage(
                cmd.flag("json"),
                &cmd.path,
                "Use either --check or --remove, not both.",
            ));
        }
        (true, false) => Action::Check,
        (false, true) => Action::Remove,
        _ => Action::Install,
    };
    let signals = QuitSignals::listen().ok()?;
    let result = match cmd.path.as_str() {
        "setup codex" => codex::setup(cmd, action, &signals.status),
        "mcp print" | "mcp install" | "setup mcp" => mcp::setup(cmd, action, &signals.status),
        _ => tmux::setup(cmd, action, &signals.status),
    };
    if let Some(status) = process::interrupted_exit(&signals.status) {
        return Some(Ok(status));
    }
    Some(match result {
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(ExitCode::FAILURE),
        Err(_) => failed(
            "Could not verify or update the selected configuration. Check its path, ownership and permissions.",
        ),
        out => out,
    })
}

fn retired(cmd: &Invocation) -> Status {
    output::usage(cmd.flag("json"), &cmd.path, &super::CONTENT.retired)
}

fn failed(message: &str) -> Status {
    output::diagnostic(&format!("ERROR: {message}"));
    Ok(ExitCode::FAILURE)
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn home() -> io::Result<PathBuf> {
    let path = PathBuf::from(settings::var("HOME").ok_or_else(invalid)?);
    if !path.is_absolute() || path.to_string_lossy().contains(char::is_control) {
        return Err(invalid());
    }
    settings::absolute(&path).ok_or_else(invalid)
}

/// A missing file stays missing through the prompt. Only create missing
/// parents after confirmation, one component at a time under a held directory.
fn create_parents(path: &Path, signal: &AtomicUsize) -> io::Result<()> {
    let Some(ancestor) = path.ancestors().find(|dir| !inputs::absent(dir)) else {
        return Err(invalid());
    };
    let mut current = ancestor.to_path_buf();
    let mut parent = Directory::hold(ancestor, false).ok_or_else(invalid)?;
    for component in path.strip_prefix(ancestor).map_err(|_| invalid())? {
        if process::interrupted_exit(signal).is_some() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        parent.ensure_child(&CString::new(component.as_encoded_bytes())?)?;
        current.push(component);
        parent = Directory::hold(&current, false).ok_or_else(invalid)?;
    }
    Ok(())
}

struct File {
    path: PathBuf,
    update: Option<Update>,
}

impl File {
    fn read(path: &Path) -> io::Result<Self> {
        let update = if inputs::absent(path) {
            None
        } else {
            Some(
                Update::read(path)
                    .filter(|u| u.previous().is_some())
                    .ok_or_else(invalid)?,
            )
        };
        Ok(Self {
            path: path.to_owned(),
            update,
        })
    }
    fn content(&self) -> Option<&str> {
        self.update.as_ref().and_then(Update::previous)
    }
    fn publish(&self, text: &str, signal: &AtomicUsize) -> io::Result<bool> {
        self.publish_checked(text, signal, || Some(()))
    }
    fn publish_checked(
        &self,
        text: &str,
        signal: &AtomicUsize,
        validate: impl Fn() -> Option<()>,
    ) -> io::Result<bool> {
        validate().ok_or_else(invalid)?;
        if let Some(update) = &self.update {
            return update.publish(text, signal, validate);
        }
        create_parents(self.path.parent().ok_or_else(invalid)?, signal)?;
        let update = Update::read(&self.path)
            .filter(|u| u.previous().is_none())
            .ok_or_else(invalid)?;
        update.publish(text, signal, validate)
    }
}

/// Setup stops at a native project, package boundary or checkout. A legacy
/// Compose marker alone is not a boundary for client files.
fn project_root(cmd: &Invocation) -> io::Result<Option<PathBuf>> {
    use crate::config::init::scan::{self, Existing};
    let start =
        settings::absolute(Path::new(cmd.value("path").unwrap_or("."))).ok_or_else(invalid)?;
    if start.to_string_lossy().contains(char::is_control) {
        return Err(invalid());
    }
    for dir in start.ancestors() {
        match scan::inspect(dir).ok_or_else(invalid)? {
            Existing::Native(_) => return Ok(Some(dir.to_owned())),
            Existing::Conflict => return Ok(None),
            _ => (),
        }
        // A primary checkout uses a directory, a linked worktree a file.
        if dir.join("package.json").try_exists()? || dir.join(".git").try_exists()? {
            return Ok(Some(dir.to_owned()));
        }
    }
    Ok(Some(start))
}
