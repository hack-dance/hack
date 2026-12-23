//! Single writes use the same layer claim as overlay creation. Resolve the
//! entire target before consuming stdin, which is never replayable.
mod dialog;
pub(super) mod dotenv;
mod input;
use super::{
    write::{Destination, Write},
    yaml::Document,
    *,
};
use crate::prompt;

pub(super) fn modern(selection: &Selection) -> Option<bool> {
    has_layers(selection, false)
}

// Set and unset choose between dotenv and YAML. A case variant of a
// layer must never make either operation silently choose dotenv.
pub(super) fn has_layers(selection: &Selection, choosing_format: bool) -> Option<bool> {
    let mut found = false;
    for (dir, inherited) in std::iter::once((selection.project.dir.clone(), false))
        .chain(selection.primary.iter().map(|p| (p.join(".hack"), true)))
    {
        for entry in fs::read_dir(dir).ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let name = name.to_str()?;
            // Inspect every candidate, even after finding a modern layer.
            // A link under another spelling may escape the project. Hand
            // link resolution to the existing owner before reading stdin.
            let lower = name.to_ascii_lowercase();
            if lower.starts_with("hack.env.")
                && lower.ends_with(".yaml")
                && (!entry.file_type().ok()?.is_file()
                    || choosing_format
                        && (!name.starts_with("hack.env.") || !name.ends_with(".yaml")))
            {
                return None;
            }
            // Like hasPrimaryLocalInputs, match the primary's local suffix
            // case-insensitively for format selection, not for layer reads.
            let suffix = if choosing_format {
                lower.as_str()
            } else {
                name
            };
            if name.starts_with("hack.env.")
                && name.ends_with(".yaml")
                && (!inherited || suffix.ends_with(".local.yaml"))
            {
                found = true;
            }
        }
    }
    Some(found || selection.authored)
}

const KEY: &str = "Invalid env key: keys must match ^[A-Z_][A-Z0-9_]*$ (for example API_TOKEN). The argument is not shown because it may contain a value.";

pub(super) const SCOPE: &str = r#"Invalid env scope: scopes must be "global" or match ^[a-z0-9][a-z0-9._-]*$ (usually a compose service name). The argument is not shown because it may contain a value."#;

pub(super) fn target<'a>(
    cmd: &'a Invocation,
    typed: &'a str,
) -> Result<(&'a str, &'a str), &'static str> {
    const ASSIGNMENT: &str = r#"Invalid env key: the key argument cannot contain "=". Pass only the key (matching ^[A-Z_][A-Z0-9_]*$) and supply secret values with --value-stdin or the hidden prompt. The argument is not shown because it may contain a value."#;
    let raw = settings::trim(typed);
    if raw.is_empty() {
        return Err("Env key is required.");
    }
    if raw.contains('=') {
        return Err(ASSIGNMENT);
    }
    let service = cmd.value("service").filter(|s| !s.is_empty());
    let (scope, key) = match raw.rsplit_once('.').filter(|(s, _)| !s.is_empty()) {
        Some(_) if service.is_some() => {
            return Err("Do not combine dotted scope syntax with --service.");
        }
        Some((s, k)) => (settings::trim(s), settings::trim(k)),
        None if !layers::variable(raw) => return Err(KEY),
        None => (
            service
                .map(settings::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("global"),
            raw,
        ),
    };
    if !layers::scope_name(scope) {
        return Err(SCOPE);
    }
    if !layers::variable(key) {
        return Err(KEY);
    }
    Ok((scope, key))
}

fn warn_argv(cmd: &Invocation, raw: Option<&str>) {
    if cmd.flag("secret") && raw.is_some() && !cmd.flag("allow-secret-argv") {
        output::diagnostic(
            "WARN: The secret value was passed as an argument, so it is in your shell history. Next time, omit the value for a hidden prompt, or pipe it with --value-stdin.",
        );
    }
}

pub(crate) fn missing_input(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if cmd.flag("ref") {
        let (_, raw) = reference::arguments(cmd).ok()?;
        if let Err(reason) = reference::validate(raw) {
            return Some(output::closed(
                false,
                &format!("Refusing to store this reference: {reason}. Nothing was written."),
            ));
        }
    }
    warn_argv(cmd, cmd.value("@value"));
    None
}

pub fn run(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "path",
        "project",
        "no-interactive",
        "env",
        "service",
        "local",
        "value-stdin",
        "ref",
        "secret",
        "allow-secret-argv",
        "key-env",
        "key-file",
        "@key",
        "@value",
    ]) {
        return None;
    }
    let unset = cmd.path == "env unset";
    let interactive = prompt::available(cmd)?;
    let stdin = cmd.flag("value-stdin");
    let reference = cmd.flag("ref");
    let (typed, raw) = if reference {
        match reference::arguments(cmd) {
            Ok((k, v)) => (k, Some(v)),
            Err(e) => return Some(output::usage(false, &cmd.path, e)),
        }
    } else {
        (cmd.value("@key").unwrap_or_default(), cmd.value("@value"))
    };
    if stdin && (raw.is_some() || cmd.value("@key").is_some_and(|k| k.contains('='))) {
        return Some(output::usage(
            false,
            &cmd.path,
            "--value-stdin cannot be combined with a value argument (including KEY=value). Pass only the key and pipe the value. Nothing was stored.",
        ));
    }
    let missing = settings::trim(typed).is_empty();
    if stdin && missing {
        return Some(output::usage(
            false,
            &cmd.path,
            "--value-stdin requires the key as an argument, for example `hack env add API_TOKEN --secret --value-stdin`. Nothing was stored.",
        ));
    }
    let guided = !unset && !stdin && missing && raw.is_none_or(str::is_empty);

    let layer = match cmd.value("env") {
        None => None,
        Some(s) => resolve::overlay(s)?,
    };
    let env = layer.as_deref().unwrap_or("default");
    let local = cmd.flag("local");
    let file = match (local, layer.as_deref()) {
        (true, None) => "hack.env.local.yaml".to_owned(),
        (true, Some(label)) => format!("hack.env.{label}.local.yaml"),
        (false, _) => format!("hack.env.{env}.yaml"),
    };
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let result = (|| {
        let selected = Selection::read(cmd, signal)?;
        if cmd.path != "env add" && !has_layers(&selected, true)? {
            if !reference {
                if let Some(scope) = cmd.value("service").map(settings::trim)
                    && scope != "global"
                    && layers::scope_name(scope)
                {
                    return Some(output::usage(
                        false,
                        &cmd.path,
                        r#"--service needs env layers, but this project uses the legacy .hack/.env file, which has no per-service values. Migrate to env layers with `hack doctor --migrate-env-config` (see "Legacy repos and migration" in docs/env.md), or omit --service to change the global value."#,
                    ));
                }
                return dotenv::run(cmd, selected, layer.as_deref(), interactive, signal);
            }
            if inputs::present(&selected.project.dir.join("hack.env.json"))? {
                return Some(output::closed(
                    false,
                    "Refusing to store this reference: this project still uses the legacy env files, and a reference lives in the env layer files. Move the project first with `hack doctor --migrate-env-config`, then run this again. Nothing was written.",
                ));
            }
            execution::no_legacy(&selected.project.dir)?;
        }
        if layer.as_deref() == Some("local") {
            return None;
        }
        let target = if guided {
            None
        } else {
            Some(match target(cmd, typed) {
                Ok(pair) => pair,
                Err(message) => return Some(output::closed(false, message)),
            })
        };

        if reference && let Err(reason) = reference::validate(raw?) {
            return Some(output::closed(
                false,
                &format!("Refusing to store this reference: {reason}. Nothing was written."),
            ));
        }
        if local && layer.is_none() && legacy_local(&selected.project.root, signal)? {
            return None;
        }
        if selected.authored
            && let Some(error) = bundle::check(exe, false, signal)
        {
            return Some(error);
        }
        super::migration::automatic::run(
            cmd,
            signal,
            selected,
            || {
                if stdin {
                    input::read(signal)
                        .map(|v| Some(zeroize::Zeroizing::new(v)))
                        .map_err(|message| output::usage(false, &cmd.path, message))
                } else {
                    Ok(None)
                }
            },
            |selected, early| {
                let placement = if local {
                    Destination::Local
                } else {
                    Destination::Shared
                };
                let mut plan = Write::prepare(cmd, selected, &file, placement, signal)?;
                if plan.before.readonly() {
                    return None;
                }
                let mut doc = if plan.encrypting() || reference || guided {
                    Document::read(env, plan.before.text.as_deref())?
                } else {
                    let original = plan.before.text.as_deref();
                    match Document::read_plain_edit(env, original) {
                        Some(doc) => doc,
                        None => {
                            let error = layers::validate(original?).err()?;
                            return Some(output::closed(false, &error.at(&plan.path).message()?));
                        }
                    }
                };
                let ask_value = !unset && !stdin && raw.is_none_or(str::is_empty);
                let choice = if guided {
                    if !interactive {
                        return Some(output::failure(
                            false,
                            "E_INTERACTIVE_REQUIRED",
                            "Interactive input required: hack env add needs a key and value. Non-interactive run detected (no TTY, HACK_NO_INTERACTIVE, or --no-interactive). Pass the key as an argument and pipe the value on stdin: `<value-source> | hack env add <scope>/<KEY> --value-stdin` (add --secret for secrets). Non-secret values may also be passed as `hack env add <scope>/<KEY> <value>`; never pass secret values as arguments.",
                        ));
                    }
                    match prompt::ask(signal, |p| {
                        dialog::choose(p, &plan.selected, plan.encrypting())
                    }) {
                        Ok(choice) => {
                            plan.secret = choice.secret;
                            Some(choice)
                        }
                        Err(e) => return Some(dialog::failed(cmd, e, true)),
                    }
                } else {
                    None
                };
                let (scope, key) = match &choice {
                    Some(c) => (c.scope.as_str(), c.key.as_str()),
                    None => target?,
                };
                if ask_value && !interactive {
                    return Some(output::failure(
                        false,
                        "E_INTERACTIVE_REQUIRED",
                        &format!(
                            "Interactive input required: a value for \"{key}\" is required. Non-interactive run detected (no TTY, HACK_NO_INTERACTIVE, or --no-interactive). Pipe the value on stdin with --value-stdin (e.g. `<secret-source> | hack env add KEY --secret --value-stdin`), or run in a terminal to use the hidden prompt. Never pass secret values as arguments."
                        ),
                    ));
                }

                let Some(authority) =
                    authority::Authority::prepare(cmd, &plan, &doc, Some((scope, key)), signal)
                else {
                    return guided.then(|| authority::Refusal::Changed.report(false, false));
                };
                warn_argv(cmd, raw);
                let before = doc.encode();
                // From this point all outcomes are final, including invalid input,
                // cancellation, a lost claim and a concurrent writer winning.
                let value = if let Some(mut v) = early.flatten() {
                    Some(std::mem::take(&mut *v))
                } else if stdin {
                    match input::read(signal) {
                        Ok(v) => Some(v),
                        Err(message) if bundle::interrupted(signal).is_none() => {
                            return Some(output::usage(false, &cmd.path, message));
                        }
                        Err(_) => return Some(Ok(ExitCode::FAILURE)),
                    }
                } else if ask_value {
                    match dialog::value(signal, key, plan.encrypting(), guided) {
                        Ok(value) => Some(value),
                        Err(e) => return Some(dialog::failed(cmd, e, guided)),
                    }
                } else if unset && interactive {
                    match prompt::ask(signal, |p| {
                        p.confirm(&format!("Unset \"{key}\" from {scope} in {env}?"), true)
                    }) {
                        Ok(true) => None,
                        Ok(false) => return Some(Ok(ExitCode::SUCCESS)),
                        Err(e) => return Some(dialog::failed(cmd, e, false)),
                    }
                } else {
                    raw.map(str::to_owned)
                };
                let value = value.map(zeroize::Zeroizing::new);
                if let Some(exit) = bundle::interrupted(signal) {
                    return Some(Ok(exit));
                }
                plan.authority = match authority.and_then(|p| p.finish(&plan, signal)) {
                    Ok(owner) => owner,
                    Err(e) => return Some(e.report(false, false)),
                };
                let value = value.map(|mut protected| std::mem::take(&mut *protected));
                let value = if reference {
                    value.map(yaml::Cell::Reference)
                } else if let Some(value) = value {
                    let Some(stored) = plan.store(&mut doc, scope, key, value) else {
                        return Some(output::closed(
                            false,
                            "Could not encrypt this env value. Nothing was stored.",
                        ));
                    };
                    Some(stored)
                } else {
                    None
                };
                doc.change(scope, key, value, local && plan.selected.primary.is_some());
                let next = doc.encode();
                // Setting a value canonicalizes an older layer, even if the
                // value is unchanged. Removing an absent key is a no-op.
                let changed = before != next
                    || (!unset && plan.before.text.as_deref() != Some(next.as_str()));
                if changed || (local && !unset) {
                    if !doc.matches(&next) {
                        return Some(output::closed(
                            false,
                            "Could not encode the env layer without changing a value. Nothing was stored.",
                        ));
                    }
                    if plan.publish(&next, signal).is_err() {
                        if let Some(exit) = bundle::interrupted(signal) {
                            return Some(Ok(exit));
                        }
                        return Some(output::failure(
                            false,
                            "E_PATH_CONFLICT",
                            "Could not confirm the env layer update. Inspect the selected layer before retrying.",
                        ));
                    }
                } else if plan.check(signal).is_none() {
                    return Some(output::failure(
                        false,
                        "E_PATH_CONFLICT",
                        "The env layer changed before the command finished.",
                    ));
                }
                let status = if changed {
                    format!("Updated {}", plan.path.display())
                } else if unset {
                    format!("No {scope}.{key} entry to remove")
                } else {
                    format!("No changes needed in {}", plan.path.display())
                };
                let line = if unset {
                    status
                } else {
                    let kind = if local {
                        "worktree-local override"
                    } else {
                        "shared repo env"
                    };
                    let suffix = if reference {
                        " • external reference (op)"
                    } else if plan.created_key() {
                        " • generated project env key"
                    } else {
                        ""
                    };
                    format!("{status} • {kind} • scope={scope}{suffix}")
                };
                Some(output::text(&line).map(|()| ExitCode::SUCCESS))
            },
        )
    })();
    bundle::interrupted(signal).map(Ok).or(result)
}
