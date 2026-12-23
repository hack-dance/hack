//! Build one prompt before reading the terminal. Once input, publication or
//! an agent launch is possible, failures must not retry through another CLI.
pub(crate) mod inventory;
use super::{CONTENT, Invocation, output, settings};
use crate::{
    config::{
        init::scan,
        legacy::{self, Family},
    },
    inputs, legacy_env,
    process::{self, QuitSignals},
    prompt,
};
use serde::Deserialize;
use std::{
    env, io,
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::ExitCode,
};
use zeroize::Zeroizing;

type Status = io::Result<ExitCode>;

#[derive(Deserialize)]
pub(crate) struct Templates {
    fresh: String,
    existing: String,
    init: String,
    created: String,
    skipped: String,
}

struct Context {
    root: PathBuf,
    project: Option<&'static str>,
}

impl Context {
    fn at(start: &Path) -> Option<Result<Self, Status>> {
        Some(match legacy::discover(start)? {
            Family::Conflict => Err(inputs::conflict(false)),
            Family::Native => Err(inputs::legacy_only(false)),
            Family::Compose(project) => Ok(Self {
                project: Some(if project.dir.ends_with(".hack") {
                    ".hack"
                } else {
                    ".dev"
                }),
                root: project.root,
            }),
            Family::Absent => Ok(Self {
                root: scan::root(start)?,
                project: None,
            }),
        })
    }

    fn message(&self) -> Option<String> {
        let templates = &CONTENT.onboarding;
        let inventory = inventory::render(&self.root, self.project)?;
        let Some(project) = self.project else {
            return Some(templates.fresh.replace("{{inventory}}", &inventory));
        };
        let dir = self.root.join(project);
        let config = legacy::read(&dir)?.ok()?;
        let field = |name: &str| config[name].as_str().filter(|s| !s.is_empty());
        let host = if let Some(host) = field("dev_host") {
            host.to_owned()
        } else if let Some(text) = inputs::document(&dir.join(".env"))?.map(Zeroizing::new) {
            let values = legacy_env::parse(&text)?;
            values
                .get("DEV_HOST")
                .filter(|v| !v.is_empty())
                .map(|v| v.as_str())
                .unwrap_or("<dev_host>")
                .to_owned()
        } else {
            "<dev_host>".to_owned()
        };
        // Split the fixed template first. A marker inside a repository name,
        // script or hostname is ordinary text, never a second substitution.
        let (heading, remainder) = templates.existing.split_once("{{inventory}}")?;
        let heading = match field("name") {
            Some(name) => heading.replace("{{project}}", name),
            None => heading.replace(" (project: {{project}})", ""),
        };
        Some(heading + &inventory + &remainder.replace("{{host}}", &host))
    }
}

pub(super) fn executable(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .map(|p| p.join(name))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

fn launch(client: &Path, message: &str) -> Status {
    let mut cmd = process::tool(client.to_str().ok_or(io::ErrorKind::InvalidInput)?);
    let status = cmd.arg(message).status()?;
    Ok(ExitCode::from(
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)) as u8,
    ))
}

fn open_cursor(message: &str) -> Status {
    let mut url =
        url::Url::parse("cursor://anysphere.cursor-deeplink/prompt").expect("fixed cursor URL");
    url.query_pairs_mut().append_pair("text", message);
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let code = executable(opener)
        .and_then(|p| launch(&p, url.as_str()).ok())
        .unwrap_or(ExitCode::FAILURE);
    if code == ExitCode::SUCCESS {
        output::text(url.as_str())?;
    } else {
        output::diagnostic("WARN: Failed to open Cursor. Printing deep link + prompt instead.");
        output::text(&format!("{url}\n\n{message}"))?;
    }
    Ok(code)
}

const CLIENTS: [&str; 4] = ["cursor", "claude", "codex", "print"];
fn choose(existing: bool) -> Result<&'static str, Status> {
    let signals = QuitSignals::listen().map_err(Err)?;
    let hint = |name: &str| {
        if executable(name).is_some() {
            "opens a terminal session"
        } else {
            "CLI not found"
        }
    };
    let claude = format!("Claude CLI ({})", hint("claude"));
    let codex = format!("Codex CLI ({})", hint("codex"));
    let print = if existing {
        "Print prompt (useful for copy/paste)"
    } else {
        "Print prompt (repo context may be incomplete)"
    };
    let choice = prompt::ask(&signals.status, |p| {
        p.choose(
            "Open hack init prompt in:",
            &["Cursor (open deep link)", &claude, &codex, print],
            0,
        )
    });
    if let Some(code) = process::interrupted_exit(&signals.status) {
        return Err(Ok(code));
    }
    match choice {
        Ok(i) => Ok(CLIENTS[i]),
        Err(prompt::Error::Canceled) => Err(Ok(ExitCode::FAILURE)),
        Err(_) => Err(output::closed(false, "Could not select an agent.")),
    }
}

fn incomplete() -> Status {
    output::closed(
        false,
        "Could not prepare the onboarding prompt. Check the project files and try hack agent onboard.",
    )
}

pub(super) fn run(cmd: &Invocation) -> Option<Status> {
    if !cmd.only(&["path", "client", "no-interactive"]) {
        return None;
    }
    let start = settings::absolute(Path::new(cmd.value("path").unwrap_or(".")))?;
    let context = match Context::at(&start)? {
        Ok(ctx) => ctx,
        Err(status) => return Some(status),
    };
    let Some(mut message) = context.message() else {
        return Some(incomplete());
    };
    if cmd.path == "agent onboard" {
        return Some(output::text(&message).map(|()| ExitCode::SUCCESS));
    }
    message.push_str(&CONTENT.onboarding.init);
    let raw = cmd.value("client").unwrap_or("");
    let name = settings::trim(raw).to_ascii_lowercase();
    let client = match name.as_str() {
        "" if prompt::available(cmd)? => match choose(context.project.is_some()) {
            Ok(v) => v,
            Err(status) => return Some(status),
        },
        "" => "print",
        value if CLIENTS.contains(&value) => value,
        _ => {
            return Some(output::usage(
                false,
                "agent init",
                &format!("Invalid --client \"{raw}\". Use cursor, claude, codex, or print."),
            ));
        }
    };
    Some(match client {
        "print" => output::text(&message).map(|()| ExitCode::SUCCESS),
        "cursor" => open_cursor(&message),
        client => match executable(client) {
            Some(path) => launch(&path, &message),
            None => {
                output::diagnostic(&format!(
                    "WARN: {client} CLI not found on PATH. Printing prompt instead."
                ));
                output::text(&message).map(|()| ExitCode::FAILURE)
            }
        },
    })
}

pub(crate) fn handoff(cmd: &Invocation, root: &Path, client: &str, created: bool) -> Status {
    let context = match Context::at(root) {
        Some(Ok(ctx)) => ctx,
        Some(Err(status)) => return status,
        None => return incomplete(),
    };
    let Some(core) = context.message() else {
        return incomplete();
    };
    let before = if created {
        &CONTENT.onboarding.created
    } else {
        &CONTENT.onboarding.skipped
    };
    let message = format!("{before}{core}");
    let reason = if !prompt::available(cmd).unwrap_or(false) {
        "non-interactive run".to_owned()
    } else if let Some(path) = executable(client) {
        output::text(&format!("Handing off to {client} — starting a session…"))?;
        // Init owns the scaffold result. The client's exit status must not
        // roll that back or trigger a second session.
        launch(&path, &message)?;
        return Ok(ExitCode::SUCCESS);
    } else {
        format!("{client} not found on PATH")
    };
    output::text(&format!(
        "Could not launch an agent session ({reason}).\nPaste the prompt below into a fresh agent session, or run:\n  {client} \"<prompt below>\"\n\n----- hack onboarding prompt -----\n{message}\n----- end prompt -----\n"
    ))?;
    Ok(ExitCode::SUCCESS)
}

/// MCP writes only protocol frames. Never call a CLI diagnostic or echo a
/// failed inventory's inputs from the server thread.
pub(crate) fn mcp_inventory(start: &Path) -> Result<String, &'static str> {
    const FAILED: &str = "E_UNEXPECTED";
    let context = match legacy::discover(start).ok_or(FAILED)? {
        Family::Conflict => return Err("E_NATIVE_PROJECT_CONFLICT"),
        Family::Native => return Err("E_NATIVE_PROJECT_UNSUPPORTED"),
        Family::Compose(project) => Context {
            project: Some(if project.dir.ends_with(".hack") {
                ".hack"
            } else {
                ".dev"
            }),
            root: project.root,
        },
        Family::Absent => Context {
            root: scan::root(start).ok_or(FAILED)?,
            project: None,
        },
    };
    context.message().ok_or(FAILED)
}

/// Without a repoRoot the MCP client explicitly requests a generic prompt.
/// Do not inventory the server's working directory or reinterpret user text.
pub(crate) fn mcp_without_inventory(
    fresh: bool,
    project: Option<&str>,
    host: Option<&str>,
    gap: &str,
) -> Option<String> {
    let template = if fresh {
        &CONTENT.onboarding.fresh
    } else {
        &CONTENT.onboarding.existing
    };
    let (header, body) = template.split_once('\n')?;
    let header = header.trim_end_matches(" (project: {{project}})");
    let (intro, inventory) = body.split_once("## Repo inventory (pre-computed by Hack)\n\n")?;
    let (_, rest) = inventory.split_once("{{inventory}}")?;
    let rest = if fresh {
        if let Some(host) = host {
            rest.replace("<project>.hack.local", "{{host}}")
                .replace("<dev_host>", "{{host}}")
                .replace("{{host}}", host)
        } else {
            rest.to_owned()
        }
    } else {
        rest.replace("{{host}}", host.unwrap_or("<dev_host>"))
    };
    let suffix = project
        .map(|p| format!(" (project: {p})"))
        .unwrap_or_default();
    Some(format!(
        "{header}{suffix}\n{intro}## Repo inventory (pre-computed by Hack)\n\n{gap}{rest}"
    ))
}
