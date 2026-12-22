use super::{
    Action, File, Status, failed, home, invalid,
    ownership::{marker, normalized, owned},
    project_root,
};
use crate::{agent::CONTENT, cli::Invocation, inputs, output, saved::Directory};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicUsize,
};

// These are the checked-in, generated Codex skills. The ownership test
// verifies their normalized hashes against the canonical render history.
pub(super) const CLI: &str = include_str!("../../../../../.codex/skills/hack-cli/SKILL.md");
pub(super) const INIT: &str = include_str!("../../../../../.codex/skills/hack-init/SKILL.md");

struct Skill {
    name: &'static str,
    path: PathBuf,
    render: &'static str,
    known: &'static [String],
}

enum Change {
    Same,
    Updated,
    Removed { retained: bool },
    Preserved(&'static str),
}

pub(super) fn setup(cmd: &Invocation, action: Action, signal: &AtomicUsize) -> Status {
    let global = cmd.flag("global");
    let root = if global {
        let Ok(path) = home() else {
            return failed("HOME is not set to an absolute path; cannot resolve Codex skill path.");
        };
        path
    } else {
        let Some(path) = project_root(cmd)? else {
            return inputs::conflict(false);
        };
        path
    };
    let base = root.join(".codex/skills");
    let skill = |name, render, known| Skill {
        name,
        path: base.join(name).join("SKILL.md"),
        render,
        known,
    };
    let cli = skill("hack-cli", CLI, &CONTENT.skills.cli);
    let init = skill("hack-init", INIT, &CONTENT.skills.init);
    if action == Action::Check {
        return check(&cli.path, &init.path, global);
    }
    let (main, other) = if action == Action::Remove {
        let other = init.change(action, signal)?;
        (cli.change(action, signal)?, other)
    } else {
        (cli.change(action, signal)?, init.change(action, signal)?)
    };
    for (file, change) in [(&cli, &main), (&init, &other)] {
        if let Change::Preserved(reason) = change {
            let next = if action == Action::Remove {
                "Delete it yourself if it is no longer needed."
            } else {
                "Move or delete it, then rerun setup to install the current version."
            };
            output::diagnostic(&format!(
                "WARN: Preserved Codex integration at {}: Hack left this path unchanged because {reason}. {next}",
                file.path.display()
            ));
            return Ok(ExitCode::SUCCESS);
        }
    }
    let path = cli.path.display();
    let same = matches!((&main, &other), (Change::Same, Change::Same));
    match (action, same) {
        (Action::Remove, true) => output::text(&format!("No Codex integration found at {path}"))?,
        (Action::Remove, false) => {
            output::text(&format!("Removed Codex integration at {path}"))?;
            if matches!(main, Change::Removed { retained: true }) {
                output::text(
                    "Removed the Hack-owned SKILL.md and kept its directory because it holds other files.",
                )?;
            }
        }
        (_, true) => output::text(&format!("No changes for Codex integration ({path})"))?,
        (_, false) => output::text(&format!("Updated Codex integration at {path}"))?,
    }
    Ok(ExitCode::SUCCESS)
}

fn check(cli: &Path, init: &Path, global: bool) -> Status {
    for (path, reference) in [(cli, CLI), (init, INIT)] {
        let content = if inputs::absent(path) {
            String::new()
        } else {
            let Some(Some(text)) = inputs::document(path) else {
                return failed("Hack-managed file exists but could not be read.");
            };
            text
        };
        if path == cli && !content.is_empty() && !marker(&content, "hack-cli") {
            return failed("Failed: Codex integration");
        }
        if normalized(&content) != normalized(reference) {
            let warning = match (path == cli, content.is_empty()) {
                (true, true) => format!("Codex integration not installed at {}", path.display()),
                (true, false) => "Codex skill content is out of date. Run: hack setup codex".into(),
                (false, true) => {
                    "hack-init skill is missing or out of date. Run: hack setup codex".into()
                }
                (false, false) => format!(
                    "hack-init skill content is out of date. Run: hack setup codex{}",
                    if global { " --global" } else { "" }
                ),
            };
            output::diagnostic(&format!("WARN: {warning}"));
            return Ok(ExitCode::FAILURE);
        }
    }
    output::text(&format!("Codex integration installed at {}", cli.display()))?;
    Ok(ExitCode::SUCCESS)
}

impl Skill {
    fn change(&self, action: Action, signal: &AtomicUsize) -> io::Result<Change> {
        let Ok(file) = File::read(&self.path) else {
            return Ok(Change::Preserved(
                if self.path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
                    "it is not a regular file"
                } else {
                    "it could not be read"
                },
            ));
        };
        if let Some(text) = file.content()
            && !owned(text, self.render, self.known)
        {
            return Ok(Change::Preserved(if marker(text, self.name) {
                "it was edited after Hack wrote it or does not match a known Hack render"
            } else {
                "it has no Hack ownership marker"
            }));
        }
        if action != Action::Remove {
            return Ok(if file.publish(self.render, signal)? {
                Change::Updated
            } else {
                Change::Same
            });
        }
        let Some(update) = file.update else {
            return Ok(Change::Same);
        };
        let parent = self.path.parent().ok_or_else(invalid)?;
        let directory = Directory::hold(parent, false).ok_or_else(invalid)?;
        update.remove(signal)?;
        directory.check().ok_or_else(invalid)?;
        // rmdir can only remove an empty leaf. Never recursively remove a
        // client directory, support files or another user-defined skill.
        let retained = match fs::remove_dir(parent) {
            Ok(()) => false,
            Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => true,
            Err(e) => return Err(e),
        };
        Ok(Change::Removed { retained })
    }
}
