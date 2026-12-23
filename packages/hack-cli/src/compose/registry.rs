//! Registry references belong to the installer's managed service scope.
//! Do not consult shell variables, the caller's package manager settings or
//! credentials learned from another service. Keep only names and locations.
use super::{Error, target::Selection};
use crate::{inputs, output, settings};
use indexmap::IndexSet;
use serde_yaml_ng::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};
const FILES: [&str; 3] = [".npmrc", ".yarnrc.yml", "bunfig.toml"];
const CHANGED: Error = Error::Closed(
    "E_CONFIG_INVALID",
    "Registry inputs changed before the installer could run. Retry the command.",
);

pub(super) fn label(spec: &Value, name: &str) -> bool {
    let Some(data) = spec.get("labels") else {
        return false;
    };
    if let Some(value) = data.get(name) {
        return value.as_bool() == Some(true) || value.as_str() == Some("true");
    }
    let expected = format!("{name}=true");
    data.as_sequence().is_some_and(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .any(|v| settings::trim(v).eq_ignore_ascii_case(&expected))
    })
}
/// Recognize an installer that needs registry preflight, including a package manager
/// in the entrypoint with the installation subcommand in a separate argv.
pub(super) fn installer(service: &Value) -> bool {
    if label(service, "hack.dependencies.bootstrap") {
        return true;
    }
    let words = ["entrypoint", "command"]
        .into_iter()
        .filter_map(|field| service.get(field))
        .flat_map(|value| match value.as_sequence() {
            Some(items) => items.iter().filter_map(Value::as_str).collect::<Vec<_>>(),
            None => value.as_str().into_iter().collect(),
        })
        .flat_map(|s| s.split(|c: char| c.is_whitespace() || c == '\u{feff}'))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    words.iter().enumerate().any(|(i, word)| {
        if !["bun", "npm", "pnpm", "yarn"]
            .iter()
            .any(|name| word.eq_ignore_ascii_case(name))
        {
            return false;
        }
        let skip = usize::from(
            words
                .get(i + 1)
                .is_some_and(|w| w.eq_ignore_ascii_case("run")),
        );
        words
            .get(i + 1 + skip)
            .is_some_and(|w| w.eq_ignore_ascii_case("install") || w.eq_ignore_ascii_case("ci"))
    })
}

#[derive(Default)]
pub(super) struct Registry {
    installers: Vec<String>,
    keys: Vec<(String, String)>,
    revision: Option<[u8; 32]>,
}

fn each_reference(text: &str, mut visit: impl FnMut(&str, usize) -> Option<()>) -> Option<()> {
    for (i, line) in text.split('\n').enumerate() {
        for (offset, _) in line.match_indices("${") {
            let tail = &line[offset + 2..];
            let count = tail
                .bytes()
                .take_while(|b| b.is_ascii_uppercase() || *b == b'_' || b.is_ascii_digit())
                .count();
            if count > 0 && !tail.as_bytes()[0].is_ascii_digit() && tail[count..].starts_with('}') {
                visit(&tail[..count], i + 1)?;
            }
        }
    }
    Some(())
}
fn snapshot(root: &Path, mut inspect: impl FnMut(&Path, &str) -> Option<()>) -> Option<[u8; 32]> {
    let mut revision = Sha256::new();
    for name in FILES {
        let path = root.join(name);
        if let Some(text) = inputs::document(&path)? {
            revision.update((text.len() as u64).to_le_bytes());
            revision.update(text.as_bytes());
            inspect(&path, &text)?;
        } else {
            revision.update(u64::MAX.to_le_bytes())
        }
    }
    Some(revision.finalize().into())
}

impl Registry {
    pub fn prepare(sel: &Selection, requested: &[&str], additional: &[String]) -> Option<Self> {
        let mut installers = Vec::new();
        for (name, spec) in sel.yaml.get("services")?.as_mapping()? {
            let name = name.as_str()?;
            if (requested.is_empty()
                || requested.contains(&name)
                || additional.iter().any(|item| item == name))
                && installer(spec)
            {
                installers.push(name.to_owned())
            }
        }
        if installers.is_empty() {
            return Some(Self::default());
        }
        installers.sort_by(|a, b| output::locale_cmp(a, b));
        let mut keys = Vec::new();
        let mut remaining = hack_config_compiler::MAX_INPUT_BYTES;
        let revision = snapshot(&sel.project.root, |path, text| {
            each_reference(text, |key, line| {
                let source = format!("{}:{line}", path.display());
                remaining = remaining.checked_sub(key.len() + source.len() + 32)?;
                keys.push((key.to_owned(), source));
                Some(())
            })
        })?;
        Some(Self {
            installers,
            keys,
            revision: Some(revision),
        })
    }
    pub fn current(&self, sel: &Selection) -> Option<()> {
        if let Some(rev) = self.revision
            && snapshot(&sel.project.root, |_, _| Some(()))? != rev
        {
            return None;
        }
        Some(())
    }
    pub fn check(&self, sel: &Selection, active: &[String]) -> Result<(), Error> {
        if self.keys.is_empty() {
            return Ok(());
        }
        self.current(sel).ok_or(CHANGED)?;
        let mut present: HashMap<String, HashSet<String>> = HashMap::new();
        sel.environment
            .compose_bindings(&sel.globals, |service, key, value, shared| {
                if !value.is_empty() || sel.supplied(service, key, shared) {
                    present
                        .entry(service.to_owned())
                        .or_default()
                        .insert(key.to_owned());
                }
                Some(())
            })
            .ok_or(CHANGED)?;
        for service in &self.installers {
            if !active.is_empty() && !active.contains(service) {
                continue;
            }
            let mut names = IndexSet::new();
            let mut locations = Vec::new();
            for (key, source) in &self.keys {
                if !present
                    .get(service)
                    .is_some_and(|values| values.contains(key))
                {
                    names.insert(key.as_str());
                    locations.push(source.as_str());
                }
            }
            if !names.is_empty() {
                let plural = if names.len() == 1 { "" } else { "s" };
                let keys = names.into_iter().collect::<Vec<_>>();
                let description = keys.join(", ");
                let locations = locations.join(", ");
                return Err(Error::Lifecycle {
                    code: "E_ENV_KEY_MISSING",
                    message: format!(
                        "Missing package-registry credential{plural} for service {service}: {description}. Referenced by {locations}. Add the value to that service's selected Hack env scope before startup."
                    ),
                    detail: serde_json::json!({"keys":keys}),
                    exit: 1,
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_exact_uppercase_references_are_required() {
        let mut found = Vec::new();
        each_reference(
            "${APP}:${app}:${1A}:${B:-old}\n${X${_A2}} ${APP}",
            |key, line| {
                found.push((key.to_string(), line));
                Some(())
            },
        )
        .unwrap();
        assert_eq!(
            found,
            vec![("APP".into(), 1), ("_A2".into(), 2), ("APP".into(), 2)]
        );
    }
}
