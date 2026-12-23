//! Static guidance and ordinary MCP previews need no runtime, project
//! inventory, network access or edits to an agent client's configuration.
pub(crate) mod onboarding;
mod setup;
use crate::{cli::Invocation, output, settings};
use serde::Deserialize;
pub(crate) use setup::upgrade_files;
use std::{io, process::ExitCode, sync::LazyLock};

#[derive(Deserialize)]
struct Text {
    revision: String,
    inventory: onboarding::inventory::Rules,
    onboarding: onboarding::Templates,
    skills: setup::ownership::History,
    retired: String,
    prime: String,
    patterns: String,
    cursor: String,
    claude: String,
    codex: String,
}
static CONTENT: LazyLock<Text> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../agent-text.json")).expect("generated agent text")
});

pub fn print(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    settings::activated_cli_home().ok()?;
    let text = match cmd.path.as_str() {
        "agent prime" if cmd.only(&["check", "no-interactive"]) => &CONTENT.prime,
        "agent patterns" if cmd.only(&["no-interactive"]) => &CONTENT.patterns,
        "agent init" | "agent onboard" => return onboarding::run(cmd),
        path if path.starts_with("setup ") || matches!(path, "mcp print" | "mcp install") => {
            return setup::run(cmd);
        }
        _ => return None,
    };
    Some(output::text(text).map(|()| ExitCode::SUCCESS))
}

/// The revision travels with the generated agent assets rather than a
/// separate constant maintained by the upgrade checker.
pub(crate) fn stale(root: &std::path::Path, home: &std::path::Path) -> bool {
    let marker = format!("Content revision: `{}`", CONTENT.revision);
    let check = |path: &std::path::Path, section: bool| {
        if crate::inputs::absent(path) {
            return false;
        }
        let Ok(data) = settings::read_regular(path, 1024 * 1024) else {
            return true;
        };
        let Ok(text) = std::str::from_utf8(&data) else {
            return true;
        };
        if !section {
            return !text.contains(&marker);
        }
        let start = text.contains("<!-- hack:agent-docs:start -->");
        let end = text.contains("<!-- hack:agent-docs:end -->");
        text.contains("<!-- hack:tickets:start -->")
            || text.contains("<!-- hack:tickets:end -->")
            || start != end
            || (start && !text.contains(&marker))
    };
    [root, home].iter().any(|path| {
        check(&path.join(".cursor/rules/hack.mdc"), false)
            || check(&path.join(".codex/skills/hack-cli/SKILL.md"), false)
            || !crate::inputs::absent(&path.join(".codex/skills/hack-tickets/SKILL.md"))
    }) || check(&home.join(".ai/skills/hack-cli/SKILL.md"), false)
        || ["hack", "hack-tickets"]
            .iter()
            .any(|s| !crate::inputs::absent(&home.join(".ai/skills").join(s).join("SKILL.md")))
        || ["AGENTS.md", "CLAUDE.md"]
            .iter()
            .any(|name| check(&root.join(name), true))
}
