//! Public startup refusals have different machine and terminal forms. A
//! copyable command on stderr uses the active launcher and one shell line.
//! Do not include the requested env or profiles, even in refusal guidance.
use super::*;
use report::{Answer, INCOMPLETE};

pub(super) const INVALID: &str = "E_CONFIG_INVALID";

/// A repeat start can keep running with an edited deadline. Only an
/// otherwise fresh detached launch reaches the project cap.
pub(super) fn start_cap(cmd: &Invocation, doc: &Value, host_timeout: bool) -> Option<Answer> {
    let problem = config::timeout_over_cap(doc, host_timeout)?;
    let message =
        format!("{problem} Lower it, or set HACK_COMPOSE_STARTUP_TIMEOUT_MS for one invocation.");
    Some(if cmd.flag("json") {
        Answer::Refused {
            code: INVALID,
            message,
            detail: None,
        }
    } else {
        Answer::Blocked {
            code: INVALID,
            display: format!("ERROR: {INVALID}: {message}"),
        }
    })
}

const REQUIRED: &str = "E_NATIVE_SETUP_REQUIRED";
const UNSUPPORTED: &str = "E_NATIVE_PROJECT_UNSUPPORTED";

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum Detail {
    Setup {
        runtime_setup: InstallationState,
        native_code: &'static str,
    },
    Admission(Value),
}

pub(super) fn capacity(
    cmd: &Invocation,
    exe: &Path,
    refused: native::admission::Refused,
) -> Answer {
    let launcher = launcher::launcher_name(exe).unwrap_or_else(|| "hack".into());
    let message = refused.message(&launcher::quote(&launcher));
    if cmd.flag("json") {
        Answer::Refused {
            code: INCOMPLETE,
            message,
            detail: Some(Detail::Admission(refused.detail())),
        }
    } else {
        Answer::Blocked {
            code: INCOMPLETE,
            display: format!("ERROR: {INCOMPLETE}: {message}"),
        }
    }
}

fn blocker(
    thing: &str,
    problem: &str,
    needs: &str,
    command: Option<String>,
    color: bool,
) -> String {
    let mark = if color { "\x1b[33m!\x1b[0m" } else { "!" };
    let mut text = format!("{mark} {thing}  {problem}");
    if let Some(command) = command {
        text.push_str(&format!("\n  {needs}. run:\n  {command}"));
    }
    text
}

fn color() -> Option<bool> {
    Some(io::stderr().is_terminal() && settings::color_allowed()?)
}

fn can_print(cmd: &Invocation) -> bool {
    if cmd
        .value("project")
        .is_some_and(|name| crate::project::selector(name).as_deref() != Ok(name))
    {
        return false;
    }
    if let Some(path) = cmd.value("path")
        && let Some((key, _)) = settings::trim(path).split_once('=')
        && key
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return false;
    }
    cmd.value("branch").is_none_or(|branch| {
        branch
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && branch
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b))
    })
}

pub(super) fn selection(cmd: &Invocation, exe: &Path, down: Option<&[String]>) -> Option<Answer> {
    let (action, problem, needs) = match down {
        None => (
            "down",
            "already running with a different or unknown selection".into(),
            "this start needs the running instance stopped first",
        ),
        Some(names) => (
            "restart",
            format!(
                "already running with services not at their required state ({})",
                names.join(", ")
            ),
            "this start needs the running instance restarted",
        ),
    };
    let command = if can_print(cmd) {
        let launcher = launcher::launcher_name(exe)?;
        let flags: Vec<_> = ["path", "project", "branch"]
            .into_iter()
            .filter_map(|key| cmd.value(key).map(|value| format!("--{key}={value}")))
            .collect();
        let mut words = vec![launcher.as_str(), action];
        words.extend(flags.iter().map(String::as_str));
        Some(launcher::single_line(&words))
    } else {
        None
    };
    Some(Answer::Blocked {
        code: INCOMPLETE,
        display: blocker("project", &problem, needs, command, color()?),
    })
}

pub(super) fn targeted(cmd: &Invocation) -> Answer {
    let message = crate::authored::TARGETED_START;
    if cmd.flag("json") {
        Answer::Refused {
            code: UNSUPPORTED,
            message: message.into(),
            detail: None,
        }
    } else {
        Answer::Blocked {
            code: UNSUPPORTED,
            display: format!("ERROR: {UNSUPPORTED}: {message}"),
        }
    }
}

pub(super) fn setup(inspection: setup::Inspection, exe: &Path, cmd: &Invocation) -> Option<Answer> {
    use InstallationState::*;
    let state = inspection.state;
    let resume = matches!(state, NotSetUp | PartialResumable | UpgradeAvailable);
    if resume && !cmd.flag("json") {
        // The existing setup owner preserves the preview, consent and
        // continuation when the user can answer a prompt.
        if !cmd.flag("no-interactive")
            && !settings::non_interactive()?
            && io::stdin().is_terminal()
            && io::stdout().is_terminal()
        {
            return None;
        }
        let problem = if state == UpgradeAvailable {
            "provider upgrade required"
        } else {
            "setup required"
        };
        let launcher = launcher::launcher_name(exe)?;
        let command = launcher::single_line(&[&launcher, "native", "setup", "--accept-downloads"]);
        return Some(Answer::Blocked {
            code: REQUIRED,
            display: blocker(
                "native runtime",
                problem,
                "this start needs the native runtime",
                Some(command),
                color()?,
            ),
        });
    }
    if matches!(state, UnsupportedHost | Ready) {
        return None;
    }
    let message = crate::native::setup_guidance(exe, state)?;
    let code = if resume { REQUIRED } else { INCOMPLETE };
    if cmd.flag("json") {
        Some(Answer::Refused {
            code,
            message,
            detail: Some(Detail::Setup {
                runtime_setup: state,
                native_code: inspection.code,
            }),
        })
    } else {
        Some(Answer::Blocked {
            code,
            display: format!("ERROR: {code}: {message}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_blocker_mark_is_colored_and_unsafe_commands_are_omitted() {
        assert_eq!(
            blocker("project", "problem", "need", Some("hack next".into()), true),
            "\x1b[33m!\x1b[0m project  problem\n  need. run:\n  hack next"
        );
        assert_eq!(
            blocker("project", "problem", "need", None, false),
            "! project  problem"
        );
    }
}
