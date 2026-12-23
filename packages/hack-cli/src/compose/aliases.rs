//! Checkout-local internal host aliases. Only a verified primary can
//! contribute inherited entries. A null in this checkout hides an earlier
//! managed value without deleting it or masking a Caddy route.
mod command;
pub use command::manage;

use super::target::Selection;
use crate::{inputs, output::object_order, settings};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

const FILE: &str = "extra-hosts.json";
type Entries = IndexMap<String, Option<String>>;

fn nonempty(text: &str) -> Option<&str> {
    let trimmed = settings::trim(text);
    (!trimmed.is_empty()).then_some(trimmed)
}

fn parse(text: &str) -> Option<Entries> {
    if text.is_empty() {
        return Some(Entries::new());
    }
    let mut raw = serde_json::from_str::<Entries>(text).ok()?;
    object_order(&mut raw);
    let mut entries = Entries::new();
    for (key, value) in raw {
        let target = match value {
            Some(value) => Some(nonempty(&value)?.to_owned()),
            None => None,
        };
        entries.insert(nonempty(&key)?.to_owned(), target);
    }
    object_order(&mut entries);
    Some(entries)
}

/// Keep the original bytes for edits. The parsed map alone cannot tell a
/// concurrent rewrite from the same keys in a different order.
#[derive(PartialEq)]
struct Source {
    path: PathBuf,
    text: Option<String>,
    entries: Entries,
}

impl Source {
    fn read(dir: &Path) -> Option<Self> {
        let internal = dir.join(".internal");
        let path = internal.join(FILE);
        let text = if inputs::absent(&internal) {
            None
        } else {
            inputs::document(&path)?
        };
        let entries = parse(text.as_deref().unwrap_or_default())?;
        Some(Self {
            path,
            text,
            entries,
        })
    }
}

#[derive(PartialEq)]
struct Maps {
    primary: Option<Source>,
    local: Source,
}

#[derive(Default, Serialize)]
struct Effective<'a> {
    hosts: IndexMap<String, String>,
    origins: IndexMap<String, &'a Path>,
}

impl<'a> Effective<'a> {
    fn merge(&mut self, entries: &Entries, origin: &'a Path) {
        // Remove hidden entries in one pass. Shifting once per tombstone
        // would take quadratic time on a large inherited map.
        let visible = |key: &String| entries.get(key).is_none_or(Option::is_some);
        self.hosts.retain(|key, _| visible(key));
        self.origins.retain(|key, _| visible(key));
        for (key, target) in entries {
            if let Some(target) = target {
                self.hosts.insert(key.clone(), target.clone());
                self.origins.insert(key.clone(), origin);
            }
        }
    }
}

impl Maps {
    fn read(dir: &Path, primary_root: Option<&Path>) -> Option<Self> {
        let primary = if let Some(root) = primary_root {
            Some(Source::read(&root.join(".hack"))?)
        } else {
            None
        };
        Some(Self {
            primary,
            local: Source::read(dir)?,
        })
    }

    fn effective(&self, configured: Option<&Entries>) -> Effective<'_> {
        let mut result = Effective::default();
        if let Some(primary) = &self.primary {
            result.merge(&primary.entries, &primary.path);
        }
        if let Some(values) = configured {
            result.merge(values, Path::new("internal.extra_hosts"));
        }
        result.merge(&self.local.entries, &self.local.path);
        object_order(&mut result.hosts);
        object_order(&mut result.origins);
        result
    }
}

/// The legacy config reader trims strings and ignores non-string settings.
/// Read the original JSON order since the selected Value may sort object keys.
fn config_entries(dir: &Path, settings: &Value) -> Option<Entries> {
    #[derive(Deserialize)]
    struct Config {
        internal: Internal,
    }
    #[derive(Deserialize)]
    struct Internal {
        extra_hosts: IndexMap<String, Value>,
    }

    let mut entries = Entries::new();
    if !settings
        .pointer("/internal/extra_hosts")
        .is_some_and(Value::is_object)
    {
        return Some(entries);
    }
    let text = inputs::document(&dir.join("hack.config.json"))??;
    let mut raw = serde_json::from_str::<Config>(&text)
        .ok()?
        .internal
        .extra_hosts;
    if serde_json::to_value(&raw).ok()? != settings["internal"]["extra_hosts"] {
        return None;
    }
    object_order(&mut raw);
    for (key, value) in raw {
        if let Some(name) = nonempty(&key)
            && name != "__proto__"
            && let Some(target) = value.as_str().and_then(nonempty)
        {
            entries.insert(name.to_owned(), Some(target.to_owned()));
        }
    }
    Some(entries)
}

pub(super) fn for_run(selection: &Selection) -> Option<Vec<(String, String)>> {
    project_aliases(
        &selection.project.dir,
        selection.environment.inherited_root(),
        &selection.compose.settings,
    )
}

pub(crate) fn project_aliases(
    dir: &Path,
    primary: Option<&Path>,
    settings: &Value,
) -> Option<Vec<(String, String)>> {
    let maps = Maps::read(dir, primary)?;
    Some(
        maps.effective(Some(&config_entries(dir, settings)?))
            .hosts
            .into_iter()
            .collect(),
    )
}
