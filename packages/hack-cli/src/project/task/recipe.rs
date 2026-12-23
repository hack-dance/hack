//! Only a fully checked projection, in wire order, can leave this module.
use super::{
    Defer, EXECUTION, RULES, Read, Refusal, Target, Value, Verdict, Yaml, pins, program, valid_id,
};
use crate::{output, project::target::identifier, settings};
use serde::{Deserialize, Serialize};
use std::io;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Recipe {
    id: String,
    pub summary: String,
    runner: Runner,
    argv: Vec<String>,
    workdir: Option<String>,
    env: Scope,
    requires: Vec<String>,
    effects: Vec<String>,
    prerequisites: Vec<String>,
    checks: Vec<String>,
    cleanup: Vec<String>,
    provenance: Provenance,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Runner {
    ComposeService {
        service: String,
        definition_sha256: String,
    },
    Host {
        profile: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    overlay: Option<String>,
    keys: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Provenance {
    source: String,
    inputs: Vec<Pin>,
    review: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pin {
    pub path: String,
    pub pointer: Option<String>,
    pub sha256: String,
}

fn bounded(s: &str, max: usize) -> bool {
    !s.is_empty() && s.encode_utf16().count() <= max && !s.chars().any(char::is_control)
}

fn text(s: &str) -> bool {
    bounded(s, 280) && !settings::trim(s).is_empty()
}

fn token(s: &str) -> bool {
    valid_id(s) && s.as_bytes()[0].is_ascii_lowercase()
}

fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn unique(values: &[String], limit: usize, check: fn(&str) -> bool) -> bool {
    values.len() <= limit
        && values
            .iter()
            .enumerate()
            .all(|(i, s)| check(s) && !values[..i].contains(s))
}

fn env_key(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && !s.as_bytes()[0].is_ascii_digit()
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn inputs(pins: &[Pin]) -> Read<bool> {
    if !(1..=16).contains(&pins.len()) {
        return Ok(false);
    }
    for (i, pin) in pins.iter().enumerate() {
        if !pin.path.is_ascii() {
            return Err(Defer);
        }
        if !bounded(&pin.path, 512)
            || !pins::safe(&pin.path)
            || !digest(&pin.sha256)
            || pin
                .pointer
                .as_ref()
                .is_some_and(|s| !s.starts_with('/') || !bounded(s, 256))
            || pins[..i]
                .iter()
                .any(|old| old.path == pin.path && old.pointer == pin.pointer)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

impl Recipe {
    fn consistent(&self) -> bool {
        let needs = |name: &str| self.requires.iter().any(|s| s == name);
        if !unique(&self.requires, 16, token)
            || !unique(&self.effects, 16, token)
            || self.effects.is_empty()
            || (!self.env.keys.is_empty() && !needs("managed_env"))
        {
            return false;
        }
        self.effects
            .iter()
            .all(|effect| match RULES["effects"].get(effect) {
                Some(Value::String(grant)) => needs(grant),
                Some(Value::Null) => {
                    effect == "creates_ephemeral_container"
                        && matches!(self.runner, Runner::ComposeService { .. })
                }
                _ => false,
            })
    }

    fn valid(&self) -> Read<bool> {
        let runner = match &self.runner {
            Runner::Host { profile } => token(profile),
            Runner::ComposeService {
                service,
                definition_sha256,
            } => identifier(service, false) && digest(definition_sha256),
        };
        Ok(runner
            && valid_id(&self.id)
            && text(&self.summary)
            && (1..=64).contains(&self.argv.len())
            && !self.argv[0].starts_with('-')
            && self.argv.iter().all(|s| bounded(s, 1024))
            && self.workdir.as_ref().is_none_or(|s| {
                bounded(s, 512) && s.starts_with('/') && !s.split('/').any(|p| p == "..")
            })
            && self
                .env
                .overlay
                .as_ref()
                .is_none_or(|s| identifier(s, false))
            && unique(&self.env.keys, 32, env_key)
            && !self.checks.is_empty()
            && !self.cleanup.is_empty()
            && [&self.prerequisites, &self.checks, &self.cleanup]
                .iter()
                .all(|items| items.len() <= 8 && items.iter().all(|s| text(s)))
            && self.provenance.source == "repository_script"
            && text(&self.provenance.review)
            && self.consistent()
            && inputs(&self.provenance.inputs)?)
    }

    fn missing(&self) -> Option<Refusal> {
        let contains = |table: &str, s: &str| {
            RULES[table]
                .as_array()
                .expect("generated capabilities")
                .iter()
                .any(|v| v == s)
        };
        let mut known = Vec::new();
        let mut unknown = 0;
        for name in &self.requires {
            if contains("ungranted", name) {
                known.push(name.clone())
            } else if !contains("grants", name) {
                unknown += 1
            }
        }
        (!known.is_empty() || unknown > 0).then(|| Refusal {
            missing_capabilities: Some(known),
            unknown_capabilities: Some(unknown),
            ..Refusal::new("missing_capability")
        })
    }

    pub fn emit(&self) -> io::Result<()> {
        let Runner::ComposeService { service, .. } = &self.runner else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        let names = |values: &[String]| {
            if values.is_empty() {
                "-".to_owned()
            } else {
                values.join(", ")
            }
        };
        output::display::kv(
            "Task",
            &[
                ("Task", &self.id),
                ("Summary", &self.summary),
                ("Service", service),
                ("Argv", &serde_json::to_string(&self.argv)?),
                (
                    "Workdir",
                    self.workdir.as_deref().unwrap_or("service default"),
                ),
                ("Env overlay", self.env.overlay.as_deref().unwrap_or("base")),
                ("Env keys", &names(&self.env.keys)),
                ("Requires", &names(&self.requires)),
                ("Effects", &self.effects.join(", ")),
                ("Review", &self.provenance.review),
                ("Execution", EXECUTION),
            ],
        )
    }
}

pub(super) fn evaluate(
    entry: Value,
    target: &Target,
    definitions: &Yaml,
    reader: &mut pins::Reader,
) -> Read<Verdict> {
    if entry["provenance"]["source"]
        .as_str()
        .is_some_and(|s| s != "repository_script")
    {
        return Ok(Verdict::refused("untrusted_provenance"));
    }
    if program::inline(&entry["argv"])? {
        return Ok(Verdict::refused("inline_command"));
    }
    if entry.get("workdir").is_none() || entry["env"].get("overlay").is_none() {
        return Ok(Verdict::refused("recipe_invalid"));
    }
    let Ok(recipe) = serde_json::from_value::<Recipe>(entry) else {
        return Ok(Verdict::refused("recipe_invalid"));
    };
    if !recipe.valid()? {
        return Ok(Verdict::refused("recipe_invalid"));
    }
    let Runner::ComposeService {
        service,
        definition_sha256,
    } = &recipe.runner
    else {
        return Ok(Verdict::refused("unapproved_host_profile"));
    };
    if let Some(refusal) = recipe.missing() {
        return Ok(Verdict::Refused { refusal });
    }
    if recipe.env.overlay != target.env.overlay {
        return Ok(Verdict::refused("env_scope_mismatch"));
    }
    let Some(service) = definitions
        .get("services")
        .and_then(|services| services.get(service.as_str()))
    else {
        return Ok(Verdict::refused("service_not_found"));
    };
    if let Some(refusal) = reader.check(&recipe.provenance.inputs, service, definition_sha256)? {
        return Ok(Verdict::Refused { refusal });
    }
    Ok(Verdict::Reviewed {
        recipe: Box::new(recipe),
    })
}

/// Check the published recipe shape from a CLI response without consulting
/// files, executing commands, or granting the caller any authority.
pub(in crate::project) fn reviewed(entry: &Value) -> Option<Value> {
    if entry.get("workdir").is_none()
        || entry["env"].get("overlay").is_none()
        || program::inline(&entry["argv"]).ok()?
    {
        return None;
    }
    let recipe: Recipe = serde_json::from_value(entry.clone()).ok()?;
    if !recipe.valid().ok()?
        || !matches!(recipe.runner, Runner::ComposeService { .. })
        || recipe.missing().is_some()
    {
        return None;
    }
    serde_json::to_value(recipe).ok()
}
