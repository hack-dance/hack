//! Select the exact targets before prompting or changing any file. An error
//! with one client does not replay the request against the others.
mod bundle;
mod json;
mod toml;

use super::{Action, File, Status, failed, home, invalid, project_root};
use crate::{agent::CONTENT, cli::Invocation, inputs, output, process, prompt, settings};
use std::{path::Path, process::ExitCode, sync::atomic::AtomicUsize};

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Cursor,
    Claude,
    Codex,
}

const TARGETS: [Target; 3] = [Target::Cursor, Target::Claude, Target::Codex];

impl Target {
    fn name(self) -> &'static str {
        match self {
            Self::Cursor => "cursor",
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
    fn filename(self, user: bool) -> &'static str {
        match self {
            Self::Cursor => ".cursor/mcp.json",
            Self::Claude if user => ".claude.json",
            Self::Claude => ".mcp.json",
            Self::Codex => ".codex/config.toml",
        }
    }
    fn template(self) -> &'static str {
        match self {
            Self::Cursor => &CONTENT.cursor,
            Self::Claude => &CONTENT.claude,
            Self::Codex => &CONTENT.codex,
        }
    }
}

enum Outcome {
    Check(bool),
    Same(Option<&'static str>),
    Write(String),
}

type Change = Result<Outcome, &'static str>;

const HOME_ERROR: &str = "HOME is not set to an absolute path; cannot resolve user config path.";

pub(super) fn setup(cmd: &Invocation, action: Action, signal: &AtomicUsize) -> Status {
    let setup = cmd.path == "setup mcp";
    let print = cmd.path == "mcp print";
    let user = if setup {
        cmd.flag("global")
    } else {
        match settings::trim(cmd.value("scope").unwrap_or("project"))
            .to_ascii_lowercase()
            .as_str()
        {
            "user" => true,
            "project" => false,
            other => {
                return output::usage(
                    false,
                    &cmd.path,
                    &format!("Invalid --scope: {other} (expected \"user\" or \"project\")"),
                );
            }
        }
    };
    let root = if user {
        home().ok()
    } else if setup {
        let Some(base) = project_root(cmd)? else {
            return inputs::conflict(false);
        };
        Some(base)
    } else {
        Some(settings::absolute(Path::new(cmd.value("path").unwrap_or("."))).ok_or_else(invalid)?)
    };
    if root
        .as_ref()
        .is_some_and(|p| p.to_string_lossy().contains(char::is_control))
    {
        return Err(invalid());
    }
    let mut targets = TARGETS
        .into_iter()
        .filter(|t| cmd.flag("all") || cmd.flag(t.name()))
        .collect::<Vec<_>>();
    if targets.is_empty() {
        if setup {
            return output::usage(
                false,
                &cmd.path,
                "Select an MCP client with --cursor, --claude or --codex, or explicitly pass --all.",
            );
        }
        if !prompt::available(cmd).ok_or_else(invalid)? {
            return output::failure(
                false,
                "E_INTERACTIVE_REQUIRED",
                "Interactive input required: hack mcp needs at least one target. Non-interactive run detected (no TTY, HACK_NO_INTERACTIVE, or --no-interactive). Pass --all, or any of --cursor, --claude, --codex.",
            );
        }
        let Ok(selected) = prompt::ask(signal, |p| {
            p.multiple_named(
                "Select MCP clients to configure:",
                &[("Cursor", false), ("Claude CLI", false), ("Codex", false)],
                "client",
            )
        }) else {
            return Ok(ExitCode::FAILURE);
        };
        targets.extend(selected.into_iter().map(|index| TARGETS[index]));
    }
    let bundle = if cmd.value("bundle").is_some() {
        if cmd.value("cli").is_none() {
            return output::usage(
                false,
                &cmd.path,
                "--bundle requires an explicit --cli executable",
            );
        }
        match bundle::Bundle::prepare(cmd, !print, signal) {
            Ok(bundle) => Some(bundle),
            Err(message) => return failed(message),
        }
    } else {
        if cmd.value("cli").is_some() || cmd.value("runtime-directory").is_some() {
            return output::usage(
                false,
                &cmd.path,
                "--cli and --runtime-directory require --bundle",
            );
        }
        None
    };
    let Some(root) = root else {
        for target in targets {
            if print {
                output::diagnostic(&format!("{}: {HOME_ERROR}", target.name()));
            } else {
                failed(HOME_ERROR)?;
            }
        }
        return Ok(ExitCode::FAILURE);
    };
    let mut snippets = vec![];
    let mut status = ExitCode::SUCCESS;
    for target in &targets {
        if let Some(code) = process::interrupted_exit(signal) {
            return Ok(code);
        }
        let name = target.name();
        let path = root.join(target.filename(user));
        let display = path.display();
        let snippet = match &bundle {
            None => target.template().to_owned(),
            Some(b) => {
                let result = if *target == Target::Codex {
                    toml::snippet(&b.launch, target.template())
                } else {
                    json::snippet(&b.launch, *target == Target::Claude)
                };
                match result {
                    Ok(value) => value,
                    Err(message) => return failed(message),
                }
            }
        };
        if print {
            if targets.len() > 1 {
                output::diagnostic(&format!("{name} -> {display}"));
            }
            snippets.push(snippet);
            continue;
        }
        match change(*target, &path, action, signal, &snippet, bundle.as_ref()) {
            Err(error) => status = failed(error)?,
            Ok(Outcome::Check(false)) => {
                output::diagnostic(&format!("WARN: MCP config not installed at {display}"));
                status = ExitCode::FAILURE;
            }
            Ok(Outcome::Check(true)) => {
                output::text(&format!("MCP config installed at {display}"))?
            }
            Ok(Outcome::Same(Some(message))) => output::text(message)?,
            Ok(Outcome::Same(None)) if action == Action::Remove => {
                output::text(&format!("No MCP config found at {display}"))?
            }
            Ok(Outcome::Same(None)) => {
                let label = if setup { "MCP config" } else { name };
                output::text(&format!("No changes for {label} ({display})"))?;
            }
            Ok(Outcome::Write(_)) => {
                let verb = if action == Action::Remove {
                    "Removed"
                } else {
                    "Updated"
                };
                let prefix = if setup {
                    String::new()
                } else {
                    format!("{name} ")
                };
                output::text(&format!("{verb} {prefix}MCP config at {display}"))?;
            }
        }
    }
    if print {
        if bundle.as_ref().is_some_and(|b| b.check().is_none()) {
            return failed("MCP bundle changed before preview.");
        }
        output::text(&snippets.join("\n\n"))?;
    }
    Ok(status)
}

fn change(
    target: Target,
    path: &Path,
    action: Action,
    signal: &AtomicUsize,
    snippet: &str,
    bundle: Option<&bundle::Bundle>,
) -> Change {
    let file = File::read(path).map_err(|_| "Could not read MCP config safely.")?;
    let text = file.content().unwrap_or_default();
    if text.is_empty() && action != Action::Install {
        return Ok(if action == Action::Check {
            Outcome::Check(false)
        } else {
            Outcome::Same(None)
        });
    }
    let outcome = if target == Target::Codex {
        toml::edit(text, action, snippet, bundle.is_some())?
    } else {
        json::edit(text, action, snippet, bundle.is_some())?
    };
    if let Outcome::Write(next) = &outcome {
        if next.len() > hack_config_compiler::MAX_INPUT_BYTES {
            return Err("Updated MCP config is too large.");
        }
        if !file
            .publish_checked(next, signal, || match bundle {
                Some(b) => b.check(),
                None => Some(()),
            })
            .map_err(|_| "Could not update MCP config safely.")?
        {
            return Ok(Outcome::Same(None));
        }
    }
    Ok(outcome)
}
