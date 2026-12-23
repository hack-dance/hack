//! Legacy Compose dotenv edits. Never turn a missing YAML layer into
//! permission to write a secret, skip a mirror or change a service value.
use super::*;
use crate::{compose::Exclusion, inputs::Prior, legacy_env};
use hack_config_compiler::MAX_INPUT_BYTES;
use indexmap::IndexMap;
use zeroize::Zeroizing;

#[derive(PartialEq)]
pub(in crate::config::environment) struct Policy {
    global: Option<Prior>,
    project: Prior,
    contract: Prior,
}

impl Policy {
    fn read(selected: &Selection) -> Option<Self> {
        let dir = &selected.project.dir;
        // The linked checkout owns its dotenv. Write::check revalidates
        // the primary and rejects newly inherited layers after stdin.
        if selected.authored
            || !settings::var("HACK_GLOBAL_CONFIG_PATH")?.is_empty()
            || !inputs::absent(&dir.join(".env.state.json"))
        {
            return None;
        }
        Some(Self {
            // A first launch need not have created its home. Recheck
            // absence just like an existing policy before publication.
            global: if inputs::absent(&selected.home) {
                None
            } else {
                Some(Prior::read(&selected.home.join("hack.config.json"))?)
            },
            project: Prior::read(&dir.join("hack.config.json"))?,
            contract: Prior::read(&dir.join("hack.env.json"))?,
        })
    }

    pub(in crate::config::environment) fn check(&self, selected: &Selection) -> Option<()> {
        (Self::read(selected)? == *self).then_some(())
    }

    fn declared(&self, key: &str, unset: bool) -> Option<bool> {
        let settings = backend::legacy_settings(
            self.global.as_ref().and_then(|p| p.text.as_deref()),
            self.project.text.as_deref(),
        )?;
        // With a backend mirror or an active store, the compatibility
        // owner has to perform both halves of the mutation.
        if settings["storePlaintextInBackend"].as_bool()?
            || (unset
                && (settings["backend"] != "keychain"
                    || settings::var("HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK")? != "1"))
        {
            return None;
        }
        match self.contract.text.as_deref() {
            Some(text) => migration::plain_declaration(text, key),
            None => Some(false),
        }
    }
}

type Map = IndexMap<String, Zeroizing<String>>;

fn serialize(values: &Map) -> Option<Zeroizing<String>> {
    let mut keys = values.keys().collect::<Vec<_>>();
    keys.sort_by(|a, b| output::locale_cmp(a, b));
    let mut result = Zeroizing::new(String::new());
    for key in keys {
        result.push_str(key);
        result.push('=');
        materialize::quote(&mut result, &values[key]);
        result.push('\n');
        if result.len() > MAX_INPUT_BYTES {
            return None;
        }
    }
    if values.is_empty() {
        result.push('\n');
    }
    Some(result)
}

fn prior(text: Option<&str>) -> Option<Map> {
    let Some(raw) = text.filter(|s| !s.is_empty()) else {
        return Some(Map::new());
    };
    let entries = legacy_env::parse(raw)?;
    // Leave comments, duplicate keys and nonstandard spellings to their
    // existing owner. No input has been consumed at this point.
    (entries.keys().all(|name| layers::variable(name)) && serialize(&entries)?.as_str() == raw)
        .then_some(entries)
}

pub(super) fn run(
    cmd: &Invocation,
    selected: Selection,
    overlay: Option<&str>,
    interactive: bool,
    signal: &AtomicUsize,
) -> Option<io::Result<ExitCode>> {
    if cmd.flag("secret")
        || cmd
            .value("service")
            .is_some_and(|s| !matches!(settings::trim(s), "" | "global"))
    {
        return None;
    }
    let unset = cmd.path == "env unset";
    let spec = settings::trim(cmd.value("@key")?);
    let (key, value) = match (spec.split_once('='), cmd.value("@value")) {
        (Some((key, value)), None) if !unset => (settings::trim(key), Some(value)),
        (Some(_), _) => return None,
        (None, value) => (spec, value.map(|v| v.trim_end_matches(settings::space))),
    };
    if key.is_empty() || crate::process::KEY_MATERIAL.contains(&key) {
        return None;
    }
    if !layers::variable(key) {
        return Some(output::usage(false, &cmd.path, super::KEY));
    }
    let policy = Policy::read(&selected)?;
    let declared = policy.declared(key, unset)?;
    let filename = overlay.map_or_else(|| ".env".to_owned(), |name| format!(".env.{name}"));
    let exclusion = Exclusion::prepare(&selected.project, signal)?;
    let plan = Write::prepare(
        cmd,
        selected,
        &filename,
        Destination::Dotenv(Box::new(policy)),
        signal,
    )?;
    if plan.before.readonly() {
        return None;
    }
    let mut values = prior(plan.before.text.as_deref())?;
    let removed = if unset {
        if interactive {
            let path = output::label(&plan.path.to_string_lossy());
            let project = &plan.selected.name;
            let scope = overlay.map_or_else(String::new, |name| format!(" (env {name})"));
            let question = format!(
                "Unset \"{key}\" from {path} and keychain @ hack-{project} (native){scope}?"
            );
            match prompt::ask(signal, |p| p.confirm(&question, true)) {
                Ok(true) => {}
                Ok(false) => return Some(Ok(ExitCode::SUCCESS)),
                Err(e) => return Some(dialog::failed(cmd, e, false)),
            }
            if let Some(exit) = bundle::interrupted(signal) {
                return Some(Ok(exit));
            }
        }
        values.shift_remove(key).is_some()
    } else {
        let value = if cmd.flag("value-stdin") {
            match input::read(signal) {
                Ok(value) => value,
                Err(message) => return Some(output::usage(false, &cmd.path, message)),
            }
        } else {
            value.filter(|v| !v.is_empty())?.to_owned()
        };
        values.insert(key.to_owned(), Zeroizing::new(value));
        false
    };
    // Input or confirmation may have been consumed. From here, a conflict,
    // cancellation or refused Git exclusion must be final.
    Some((|| {
        let conflict = || {
            output::failure(
                false,
                "E_PATH_CONFLICT",
                "Could not confirm the private dotenv update. Inspect the selected project before retrying.",
            )
        };
        let Some(next) = serialize(&values) else {
            return conflict();
        };
        if legacy_env::parse(&next).as_ref() != Some(&values) || plan.check(signal).is_none() {
            return conflict();
        }
        if let Some(exclusion) = exclusion
            && exclusion.publish(signal).is_err()
        {
            return conflict();
        }
        let changed = (!unset || removed) && plan.before.text.as_deref() != Some(next.as_str());
        if plan.private_destination(signal).is_none() || plan.check(signal).is_none() {
            return conflict();
        }
        if (changed || (!unset && plan.before.loose())) && plan.publish(&next, signal).is_err() {
            return conflict();
        }
        let path = plan.path.display();
        let status = if changed {
            format!("Updated {path}")
        } else if unset {
            format!("No {key} in {path}")
        } else {
            format!("No changes needed in {path}")
        };
        if unset {
            output::text(&format!(
                "{status} • Secret store not checked: keychain access is disabled by HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK"
            ))?;
        } else {
            output::text(&status)?;
            if !declared {
                output::diagnostic(&format!(
                    "WARN: Hack will not read {key} from {path}: this project has no env layers, and its legacy env contract does not declare the variable, so `hack env get`, `hack env explain`, `hack env exec` and the env Hack gives to services leave it out. Hack manages and delivers values that live in env layers; `hack env migrate --json` shows whether this project can be moved to them and what would change. Compose may still use that file itself, when the Compose file substitutes ${{{key}}} from it or a service lists it under env_file."
                ));
            }
        }
        Ok(ExitCode::SUCCESS)
    })())
}
