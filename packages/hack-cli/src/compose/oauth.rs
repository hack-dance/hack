//! Plan the OAuth route edit against the original Compose document. Render
//! routes with the projected labels, but publish only under the startup
//! claims. A provider approval never authorizes other file changes.
use super::{Error, target::Selection};
use crate::{
    inputs::{self, update::Update},
    settings,
};
use serde_json::Value;
use serde_yaml_ng::Value as Yaml;
use std::{cell::Cell, path::Path, sync::atomic::AtomicUsize};

pub(super) fn suffix(config: &Value) -> Option<String> {
    (config.pointer("/oauth/enabled").and_then(Value::as_bool) == Some(true)).then(|| {
        let label = config
            .pointer("/oauth/tld")
            .and_then(Value::as_str)
            .map(settings::trim)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if label
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            label
        } else {
            "gy".to_owned()
        }
    })
}
pub(super) fn alias(value: &str, tld: &str) -> Option<String> {
    value
        .strip_suffix(".hack.local")
        .or_else(|| value.strip_suffix(".hack"))
        .map(|stem| format!("{stem}.hack.{tld}"))
}
fn expanded(input: &str, tld: &str) -> Option<String> {
    let mut hosts = indexmap::IndexSet::new();
    for host in input
        .split(',')
        .map(settings::trim)
        .filter(|v| !v.is_empty())
    {
        hosts.insert(host.to_owned());
    }
    if hosts.is_empty() {
        return None;
    }
    let more = hosts
        .iter()
        .filter_map(|s| alias(s, tld))
        .collect::<Vec<_>>();
    hosts.extend(more);
    let next = hosts.into_iter().collect::<Vec<_>>().join(", ");
    (next != input).then_some(next)
}
fn patch(input: &str, tld: &str) -> String {
    let mut labels = None;
    let mut result = String::with_capacity(input.len());
    for line in input.split_inclusive('\n') {
        let stripped = line.trim_start();
        let indent = line.len() - stripped.len();
        if !stripped.is_empty() && !stripped.starts_with('#') {
            if stripped.trim_end() == "labels:" {
                labels = Some(indent);
            } else if labels.is_some_and(|depth| indent <= depth) {
                labels = None;
            } else if labels.is_some()
                && let Some(rest) = stripped.strip_prefix("caddy:")
            {
                let raw = rest.split_once(" #").map_or(rest, |(value, _)| value);
                let trimmed = raw.trim();
                let pair = ['\'', '"']
                    .into_iter()
                    .find_map(|q| Some((q.to_string(), trimmed.strip_prefix(q)?.strip_suffix(q)?)));
                let (quote, value) = pair.unwrap_or((String::new(), trimmed));
                if let Some(new) = expanded(value, tld) {
                    result.push_str(&line[..indent]);
                    result.push_str("caddy: ");
                    result.push_str(&quote);
                    result.push_str(&new);
                    result.push_str(&quote);
                    result.push_str(&rest[raw.trim_end().len()..]);
                    continue;
                }
            }
        }
        result.push_str(line);
    }
    result
}
/// A labels-looking line in a block scalar must not become an edit of
/// a command, a shared extension or another arbitrary YAML value.
fn project(before: &Yaml, after: &Yaml, tld: &str) -> Option<()> {
    let mut allowed = before.clone();
    for (name, service) in allowed.get_mut("services")?.as_mapping_mut()? {
        if let Some(value) = service
            .get_mut("labels")
            .and_then(|map| map.get_mut("caddy"))
            && let Some(new) = after
                .get("services")?
                .get(name.as_str()?)?
                .get("labels")?
                .get("caddy")
            && value != new
        {
            let text = expanded(value.as_str()?, tld)?;
            if new.as_str()? != text {
                return None;
            }
            *value = Yaml::String(text);
        }
    }
    (&allowed == after).then_some(())
}
pub(super) struct Patch {
    update: Update,
    after: String,
    applied: Cell<bool>,
}
impl Patch {
    pub(super) fn plan(dir: &Path, config: &Value, yaml: &mut Yaml) -> Option<Option<Self>> {
        let Some(tld) = suffix(config) else {
            return Some(None);
        };
        let update = Update::read(&dir.join("docker-compose.yml"))?;
        let original = update.previous()?;
        if &serde_yaml_ng::from_str::<Yaml>(original).ok()? != yaml {
            return None;
        }
        let after = patch(original, &tld);
        if original == after {
            return Some(None);
        }
        let next = serde_yaml_ng::from_str::<Yaml>(&after).ok()?;
        project(yaml, &next, &tld)?;
        *yaml = next;
        Some(Some(Self {
            update,
            after,
            applied: Cell::new(false),
        }))
    }
    fn current(&self) -> Option<()> {
        let text = inputs::document(&self.update.path)??;
        let expected = if self.applied.get() {
            &self.after
        } else {
            self.update.previous()?
        };
        (text == expected).then_some(())
    }
}
impl Selection {
    pub(super) fn yaml_current(&self, yaml: &Yaml) -> Option<()> {
        match &self.oauth {
            None => (yaml == &self.yaml).then_some(()),
            Some(change) => change.current(),
        }
    }
    pub(super) fn source_text<'a>(&'a self, current: &'a str) -> Option<&'a str> {
        match &self.oauth {
            Some(change) if change.applied.get() && current == change.after => {
                change.update.previous()
            }
            Some(change) if change.applied.get() => None,
            _ => Some(current),
        }
    }
    pub(super) fn sync_aliases(
        &self,
        signal: &AtomicUsize,
        check: impl Fn() -> Option<()>,
    ) -> Result<(), Error> {
        let Some(change) = &self.oauth else {
            return Ok(());
        };
        let error = || {
            Error::compose(
                "Could not update Caddy aliases. Check the Compose file and its permissions.",
            )
        };
        if change.applied.get() {
            return Err(error());
        }
        self.verify_delivery(signal)?;
        change
            .update
            .publish(&change.after, signal, &check)
            .map_err(|_| error())?;
        change.applied.set(true);
        check().ok_or_else(error)?;
        self.verify_delivery(signal)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn map_labels_only_and_preserve_comments() {
        let input = "services:\r\n  app:\r\n    labels:\r\n      caddy: 'demo.hack, alt.hack.local' # keep\r\n    image: demo\r\n";
        let next = patch(input, "gy");
        assert_eq!(
            next,
            input.replace(
                "alt.hack.local",
                "alt.hack.local, demo.hack.gy, alt.hack.gy"
            )
        );
        assert_eq!(patch(&next, "gy"), next);
        let parsed = |s: &str| serde_yaml_ng::from_str::<Yaml>(s).unwrap();
        assert!(project(&parsed(input), &parsed(&next), "gy").is_some());
        let literal =
            "services:\n  web:\n    command: |\n      labels:\n        caddy: demo.hack\n";
        assert!(project(&parsed(literal), &parsed(&patch(literal, "gy")), "gy").is_none());
    }
}
