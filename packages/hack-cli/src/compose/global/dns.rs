//! Select the suffix before probing a Native installation. Compose never
//! needs a native executable or a DNS inspection for these commands.
mod custom;
mod inspect;
pub(super) use inspect::read as read_config;
mod relay;
use super::*;
use crate::{config, native};
pub(crate) use relay::doctor as doctor_route;
use serde_json::{Value, json};

const BUILTINS: [&str; 3] = ["hack", "hack.local", "hack.gy"];
const INVALID: &str = "default_domain must be a valid domain suffix, such as hack.local or hack.gy";
const RELAY: &str = "hack.local";

fn select(cmd: &Invocation, verb: &str) -> Option<Result<String, (&'static str, String)>> {
    let explicit = cmd.value("domain");
    let value = if let Some(value) = explicit {
        value.to_owned()
    } else {
        inputs::global_domain(None)?.unwrap_or_else(|| RELAY.into())
    };
    let domain = value.trim().to_ascii_lowercase();
    if !config::domain(&domain) {
        return Some(Err(("E_UNEXPECTED", INVALID.into())));
    }
    if explicit.is_none() && BUILTINS.contains(&domain.as_str()) {
        return Some(Err((
            "E_USAGE",
            format!(
                "hack global dns {verb} needs --domain: the default domain {domain} is a built-in root this command never claims.\nFor a dedicated custom suffix: hack global dns preview --domain v5.hack.gy\nTo point *.hack.local at the native relay: hack doctor --fix (inspect first with hack global dns preview --domain hack.local)\nTo undo that repair: hack global dns deactivate --domain hack.local"
            ),
        )));
    }
    if domain == RELAY && verb == "activate" {
        return Some(Err(("E_USAGE","*.hack.local is a built-in root, not a scoped claim. Repair its native route with: hack doctor --fix".to_owned())));
    }
    Some(Ok(domain))
}

fn error(machine: bool, message: &str) -> io::Result<ExitCode> {
    if machine {
        return output::failure(true, "E_UNEXPECTED", message);
    }
    output::diagnostic(&format!("ERROR: {message}"));
    Ok(ExitCode::FAILURE)
}

pub(super) fn run(cmd: &Invocation, exe: &Path, selected: bool) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["no-interactive", "domain", "json"]) {
        return None;
    }
    let verb = cmd.path.strip_prefix("global dns ")?;
    let machine = cmd.flag("json");
    let domain = match select(cmd, verb)? {
        Ok(value) => value,
        Err(("E_USAGE", msg)) => return Some(output::usage(machine, &cmd.path, &msg)),
        Err((_, msg)) => return Some(error(machine, &msg)),
    };
    if selected {
        if let Some(refusal) = native::platform_refusal() {
            return Some(output::failure(machine, "E_UNSUPPORTED_PLATFORM", &refusal));
        }
        native::observation_binary(exe)?;
    }
    let action = match verb {
        "preview" => "preview",
        "activate" => "activation",
        "deactivate" => "deactivation",
        _ => return None,
    };
    if !selected || !cfg!(target_os = "macos") {
        output::diagnostic(&format!(
            "ERROR: Native DNS {action} requires an explicitly selected macOS native candidate."
        ));
        return Some(Ok(ExitCode::FAILURE));
    }
    let home = native::selected_home()?;
    if domain == RELAY {
        let signals = QuitSignals::listen().ok()?;
        return relay::run(&home, exe, verb == "deactivate", machine, &signals.status);
    }
    if verb != "preview" && crate::prompt::available(cmd)? {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let plan = match inspect::custom(&domain, &home, &signals.status) {
        Ok(plan) => plan,
        Err(reason) => return Some(error(machine, &reason)),
    };
    if let Some(status) = interrupted_exit(&signals.status) {
        return Some(Ok(status));
    }
    if verb == "preview" {
        return Some(plan.show(machine));
    }
    if verb == "activate" && plan.active || verb == "deactivate" && !plan.active && plan.has_receipt
    {
        // A live resolver verification is still required for a recorded state.
        return None;
    }
    if verb == "deactivate" && !plan.active {
        output::diagnostic(&format!(
            "SUCCESS: No active native DNS claim for *.{domain}."
        ));
        return Some(Ok(ExitCode::SUCCESS));
    }
    output::diagnostic(&format!(
        "ERROR: Native DNS {action} requires interactive confirmation and a macOS administrator prompt."
    ));
    Some(Ok(ExitCode::FAILURE))
}
