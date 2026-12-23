use super::{Action, File, Status, failed, home, invalid};
use crate::{cli::Invocation, inputs, output, prompt, settings};
use std::{
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicUsize,
};

const HEADING: &str = "# hack session picker";

fn binding(key: char) -> String {
    format!("{HEADING}\nbind-key {key} display-popup -E -w 40% -h 60% \"hack session\"")
}

pub(super) fn setup(cmd: &Invocation, action: Action, signal: &AtomicUsize) -> Status {
    if super::super::onboarding::executable("tmux").is_none() {
        return failed("tmux not found in PATH. Install tmux first (e.g., brew install tmux)");
    }
    let home = home()?;
    let candidates = [home.join(".config/tmux/tmux.conf"), home.join(".tmux.conf")];
    let existing = candidates
        .iter()
        .filter(|path| !inputs::absent(path))
        .collect::<Vec<_>>();
    match action {
        Action::Install => {
            output::text("Setting up the recommended tmux integration for hack sessions...")?;
            let interactive = prompt::available(cmd).ok_or_else(invalid)?;
            let path = select(&home, &candidates, &existing, interactive, signal)?;
            install(File::read(&path)?, interactive, signal)
        }
        Action::Check => {
            for path in &existing {
                if inputs::document(path)
                    .flatten()
                    .ok_or_else(invalid)?
                    .contains("hack session")
                {
                    output::text(&format!("tmux integration installed at {}", path.display()))?;
                    return Ok(ExitCode::SUCCESS);
                }
            }
            output::diagnostic(if existing.is_empty() {
                "WARN: No tmux.conf found"
            } else {
                "WARN: hack session keybinding not found in tmux.conf"
            });
            Ok(ExitCode::FAILURE)
        }
        Action::Remove => {
            let mut removed = false;
            for path in existing {
                let file = File::read(path)?;
                let content = file.content().ok_or_else(invalid)?;
                if let Some(next) = without_bindings(content) {
                    file.publish(&next, signal)?;
                    output::text(&format!(
                        "Removed hack session keybinding from {}",
                        path.display()
                    ))?;
                    removed = true;
                }
            }
            if !removed {
                output::text("No hack session keybinding found to remove")?;
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn select(
    home: &Path,
    candidates: &[PathBuf; 2],
    existing: &[&PathBuf],
    interactive: bool,
    signal: &AtomicUsize,
) -> io::Result<PathBuf> {
    if let [only] = existing {
        output::text(&format!("Using {}", only.display()))?;
        return Ok(only.to_path_buf());
    }
    if !interactive {
        output::text(&format!(
            "Non-interactive run: using {} (recommended default).",
            candidates[0].display()
        ))?;
        return Ok(candidates[0].clone());
    }
    let mut first = candidates[0].display().to_string();
    let second = candidates[1].display().to_string();
    let message = if existing.is_empty() {
        first.push_str(" (recommended)");
        "No tmux.conf found. Where should we create one?"
    } else {
        "Where is your tmux.conf?"
    };
    let path = prompt::ask(signal, |p| {
        let choice = p.choose(message, &[&first, &second, "Custom path..."], 0)?;
        if let Some(path) = candidates.get(choice) {
            return Ok(path.clone());
        }
        let raw = p.text("Enter path to tmux.conf:", false, |_| None)?;
        if raw.is_empty() || raw.contains(char::is_control) {
            return Err(prompt::Error::Canceled);
        }
        let path = raw
            .strip_prefix("~/")
            .map(|tail| home.join(tail))
            .unwrap_or_else(|| PathBuf::from(raw));
        Ok(path)
    })
    .map_err(canceled)?;
    settings::absolute(&path).ok_or_else(invalid)
}

fn canceled(_: prompt::Error) -> io::Error {
    io::ErrorKind::Interrupted.into()
}

fn install(file: File, interactive: bool, signal: &AtomicUsize) -> Status {
    let path = file.path.display();
    let previous = file.content().unwrap_or_default();
    if previous.contains("hack session") {
        output::text(&format!("hack session keybinding already in {path}"))?;
        return Ok(ExitCode::SUCCESS);
    }
    let key = if interactive {
        match prompt::ask(signal, |p| {
            p.choose(
                "Add the recommended tmux binding for `hack session`?",
                &[
                    "Yes, use prefix + s (recommended)",
                    "Yes, use prefix + S (capital S)",
                    "No, I'll configure manually",
                ],
                0,
            )
        })
        .map_err(canceled)?
        {
            0 => 's',
            1 => 'S',
            _ => {
                output::text(&format!(
                    "Skipping keybinding configuration\nAdd this to your tmux.conf manually:\n\n{}",
                    binding('s')
                ))?;
                return Ok(ExitCode::SUCCESS);
            }
        }
    } else {
        output::text("Non-interactive run: using the recommended binding (prefix + s).")?;
        's'
    };
    let binding = binding(key);
    let prefix = if previous.is_empty() {
        String::new()
    } else {
        format!("{}\n\n", previous.trim_end())
    };
    file.publish(&format!("{prefix}{binding}\n"), signal)?;
    output::text(&format!(
        "Added to {path}:\n\n{binding}\n\nReload with: tmux source-file {path}"
    ))?;
    Ok(ExitCode::SUCCESS)
}

// Only the two complete generated lines are ours. In particular a customized
// popup, commented example or other binding containing "hack session" survives.
fn without_bindings(text: &str) -> Option<String> {
    let mut lines = text.split_inclusive('\n').peekable();
    let bindings = [binding('s'), binding('S')];
    let mut result = String::new();
    let mut removed = false;
    while let Some(line) = lines.next() {
        if line.trim_end_matches(['\r', '\n']) == HEADING
            && let Some(command) = lines.peek()
            && bindings
                .iter()
                .any(|b| b.lines().nth(1) == Some(command.trim_end_matches(['\r', '\n'])))
        {
            if result.ends_with("\n\n") {
                result.pop();
            }
            lines.next();
            removed = true;
        } else {
            result.push_str(line);
        }
    }
    removed.then_some(result)
}
