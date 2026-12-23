//! A launch is associated with a logical copy, not necessarily today's
//! configured name. Never substitute the default overlay for a saved base
//! selection or infer ownership from a lossy legacy key.
use super::{client::Client, target::valid};
use crate::{config, inputs, settings};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;

pub(in crate::compose) mod engine;
pub(super) use engine::{Evidence, identity};

pub(super) struct State {
    pub(super) view: View,
    original: Option<String>,
    pub selected: Option<Launch>,
}

pub(super) struct Launch {
    pub base: String,
    pub overlay: Option<String>,
    pub pinned: bool,
    pub profiles: Vec<String>,
    pub freshness: Option<super::freshness::Record>,
    engine: Option<engine::Evidence>,
}

pub(super) fn document(dir: &Path) -> Option<Option<String>> {
    let internal = dir.join(".internal");
    if inputs::absent(&internal) {
        return Some(None);
    }
    inputs::document(&internal.join("runtime-state.json"))
}

pub(super) fn digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

/// Separate launch generations share one document. Only ignore a sibling
/// whose persisted branch and base actually produce its Compose project.
/// Unknown shapes and collisions never become evidence of an absent launch.
#[derive(Clone)]
pub(super) struct View {
    branch: Option<String>,
    explicit: Option<String>,
}

impl View {
    fn local(&self, row: &Value) -> Option<bool> {
        let name = row.get("composeProject")?.as_str()?;
        let branch = match row.get("launchBranch")? {
            Value::Null => None,
            b => Some(b.as_str()?),
        };
        if branch == self.branch.as_deref() {
            return Some(true);
        }
        let base = row.get("launchComposeBase")?.as_str()?;
        let expected = branch.map_or_else(|| base.to_owned(), |b| format!("{base}--{b}"));
        if !valid(base)
            || name != expected
            || self.explicit.as_deref() == Some(name)
            || row.get("pinnedComposeBase").is_some_and(|v| v != base)
        {
            return None;
        }
        Some(false)
    }

    fn project(&self, text: Option<&str>) -> Option<(Value, Vec<Value>)> {
        self.project_for(text, None)
    }

    fn project_for(
        &self,
        text: Option<&str>,
        inventory_base: Option<&str>,
    ) -> Option<(Value, Vec<Value>)> {
        let Some(raw) = text else {
            return Some((serde_json::json!({"entries":[]}), vec![]));
        };
        let mut doc = hack_config_compiler::read_document(raw.as_bytes()).ok()?;
        inputs::import_budget(&doc)?;
        let rows = doc.get_mut("entries")?.as_array_mut()?;
        let mut local = vec![];
        let mut siblings = vec![];
        let mut ambiguous_sibling = false;
        let mut seen = std::collections::HashSet::new();
        for mut row in std::mem::take(rows) {
            let name = row.get("composeProject")?.as_str()?;
            let stamp = row.get("updatedAt")?.as_str()?;
            if !valid(name)
                || !seen.insert(name.to_owned())
                || stamp.is_empty()
                || !stamp.is_ascii()
                || settings::trim(stamp) != stamp
            {
                return None;
            }
            // Reconstruct only a literal label for read-only inventory.
            // Never synthesize a launch when validating a mutation.
            if let Some(base) = inventory_base
                && row.get("launchComposeBase").is_none()
            {
                if !valid(base) || row.get("pinnedComposeBase").is_some_and(|v| v != base) {
                    return None;
                }
                let branch = if name == base {
                    Value::Null
                } else {
                    let suffix = name.strip_prefix(base)?.strip_prefix("--")?;
                    if !valid(suffix) {
                        return None;
                    }
                    Value::String(suffix.to_string())
                };
                if row.get("launchBranch").is_some_and(|b| b != &branch) {
                    if branch.as_str() == self.branch.as_deref() {
                        return None;
                    }
                    // An old sibling can carry a stale copy name. Its
                    // label cannot displace an exact match or prove absence.
                    ambiguous_sibling = true;
                }
                row["launchComposeBase"] = Value::String(base.to_owned());
                row["launchBranch"] = branch;
                if row.get("envName").is_none() {
                    row["envName"] = Value::Null;
                }
            }
            if self.local(&row)? {
                local.push(row);
            } else {
                siblings.push(row);
            }
        }
        if ambiguous_sibling && local.is_empty() {
            return None;
        }
        *rows = local;
        Some((doc, siblings))
    }

    pub(super) fn matches(&self, observed: Option<&str>, expected: Option<&str>) -> Option<()> {
        if observed == expected {
            return Some(());
        }
        let (current, now) = self.project(observed)?;
        let (initial, then) = self.project(expected)?;
        (current == initial && now != then).then_some(())
    }

    /// Roll back an undispatched mutation without overwriting a sibling's
    /// newly published record. The writer still checks the complete bytes.
    pub(super) fn restore(&self, current: &str, original: Option<&str>) -> Option<String> {
        let mut doc = hack_config_compiler::read_document(current.as_bytes()).ok()?;
        let rows = doc.get_mut("entries")?.as_array_mut()?;
        let mut merged = vec![];
        for row in std::mem::take(rows) {
            if !self.local(&row)? {
                merged.push(row);
            }
        }
        let (mut prior, _) = self.project(original)?;
        merged.append(prior.get_mut("entries")?.as_array_mut()?);
        merged.sort_by(|a, b| {
            crate::output::locale_cmp(
                a["composeProject"].as_str().unwrap_or_default(),
                b["composeProject"].as_str().unwrap_or_default(),
            )
        });
        *rows = merged;
        Some(serde_json::to_string_pretty(&doc).ok()? + "\n")
    }
}

impl State {
    pub fn read(dir: &Path, branch: Option<&str>, explicit: Option<&str>) -> Option<Self> {
        let view = View {
            branch: branch.map(str::to_owned),
            explicit: explicit.map(str::to_owned),
        };
        let text = document(dir)?;
        let (projected, _) = view.project(text.as_deref())?;
        Self::from_view(view, text, projected)
    }

    /// Old entries only carry the final Docker label. They can prove
    /// Compose data for that exact literal label, never authorize a
    /// mutation or imply a different copy is empty.
    pub(super) fn inventory(
        dir: &Path,
        branch: Option<&str>,
        base: &str,
        requested: bool,
    ) -> Option<Result<Self, &'static str>> {
        let mut view = View {
            branch: branch.map(str::to_owned),
            explicit: None,
        };
        let text = document(dir)?;
        let (projected, siblings) = view.project_for(text.as_deref(), Some(base))?;
        let rows = projected["entries"].as_array()?;
        // An explicit environment selects today's label. Without a request,
        // prefer the associated launch. Keep legacy aliases with a lossy
        // slug on the existing resolver.
        if rows.is_empty() || (requested && crate::project::slug(base).as_deref() == Some(base)) {
            let name = super::target::project_name(base.to_owned(), branch, None).ok()?;
            if siblings.iter().any(|r| r["composeProject"] == name) {
                return Some(Err(super::target::UNRESOLVED));
            }
            // A sibling can appear during Docker discovery. Protect the
            // selected label during recheck without pinning another branch.
            view.explicit = Some(name.clone());
            let selected = Launch::exact(rows, branch, &name)?;
            return Some(Ok(Self {
                view,
                original: text,
                selected,
            }));
        }
        Self::from_view(view, text, projected).map(Ok)
    }

    /// An explicit environment resolves the configured copy independently
    /// of which base was started last. Use only complete launch records.
    pub(super) fn select_current(&mut self, base: &str) -> Option<()> {
        let branch = self.view.branch.as_deref();
        let name = super::target::project_name(base.to_owned(), branch, None).ok()?;
        let (doc, _) = self.view.project(self.original.as_deref())?;
        self.selected = Launch::exact(doc["entries"].as_array()?, branch, &name)?;
        Some(())
    }

    /// Read-only inventory with a shell override and no branch or overlay.
    /// A pin must name today's exact project. Other saved copies cannot
    /// establish either ownership or absence for the override.
    pub(super) fn pinned_inventory(dir: &Path, configured: &str) -> Option<Self> {
        let view = View {
            branch: None,
            explicit: None,
        };
        let original = document(dir)?;
        let (projected, _) = view.project(original.as_deref())?;
        let rows = projected["entries"].as_array()?;
        let row = rows.iter().find(|r| {
            r["composeProject"] == configured
                && r.get("pinnedComposeBase").is_some_and(|v| v == configured)
        });
        let selected = match row {
            Some(row) => Some(Launch::select(std::slice::from_ref(row), None, None)?),
            None => None,
        };
        Some(Self {
            view,
            original,
            selected,
        })
    }

    fn from_view(view: View, text: Option<String>, projected: Value) -> Option<Self> {
        let rows = projected["entries"].as_array()?;
        let selected = if rows.is_empty() {
            None
        } else {
            // A shell override bypasses the automatic association. A desktop
            // request already supplies the exact key and verifies it separately.
            if view.explicit.is_none() && !settings::var("COMPOSE_PROJECT_NAME")?.is_empty() {
                return None;
            }
            Some(Launch::select(
                rows,
                view.branch.as_deref(),
                view.explicit.as_deref(),
            )?)
        };
        Some(Self {
            view,
            original: text,
            selected,
        })
    }
    /// Check the label once its literal or rendered name is known.
    /// A launch already selected by the view has a unique, checked label.
    pub(super) fn bind_label(&mut self, name: String) -> Result<(), super::Error> {
        if self.selected.is_none()
            && let Some(text) = &self.original
        {
            let (_, siblings) = self
                .view
                .project(Some(text))
                .ok_or_else(|| super::Error::compose(super::target::CHANGED))?;
            if siblings.iter().any(|row| row["composeProject"] == name) {
                return Err(super::Error::Usage(
                    "Saved runtime state has an ambiguous Compose project name.".into(),
                ));
            }
        }
        self.view.explicit = Some(name);
        Ok(())
    }

    pub fn recheck(&self, dir: &Path) -> Option<()> {
        let current = document(dir)?;
        self.view
            .matches(current.as_deref(), self.original.as_deref())
    }
    pub fn verify(&self, client: &Client) -> Result<bool, String> {
        if let Some(engine) = self.selected.as_ref().and_then(|s| s.engine.as_ref()) {
            engine.verify(client)?;
            return Ok(true);
        }
        Ok(false)
    }
}

impl Launch {
    fn exact(rows: &[Value], branch: Option<&str>, name: &str) -> Option<Option<Self>> {
        match rows.iter().find(|r| r["composeProject"] == name) {
            Some(row) => Some(Some(Self::select(std::slice::from_ref(row), branch, None)?)),
            None => Some(None),
        }
    }

    fn select(rows: &[Value], branch: Option<&str>, explicit: Option<&str>) -> Option<Self> {
        let mut latest: Option<(&str, &Value)> = None;
        let mut names = std::collections::HashSet::new();
        for row in rows {
            let name = row.get("composeProject")?.as_str()?;
            let updated = row.get("updatedAt")?.as_str()?;
            if name.is_empty()
                || !names.insert(name)
                || name != settings::trim(name)
                || updated.is_empty()
                || !updated.is_ascii()
                || updated != settings::trim(updated)
            {
                return None;
            }
            let copy = match row.get("launchBranch")? {
                Value::Null => None,
                value => Some(value.as_str()?),
            };
            if copy == branch
                && explicit.is_none_or(|e| e == name)
                && latest.is_none_or(|(stamp, _)| updated > stamp)
            {
                latest = Some((updated, row));
            }
        }
        let (_, row) = latest?;
        let base = row.get("launchComposeBase")?.as_str()?;
        let name = match branch {
            Some(b) => format!("{base}--{b}"),
            None => base.to_owned(),
        };
        if !valid(base)
            || row["composeProject"] != name
            || row.get("pinnedComposeBase").is_some_and(|v| v != base)
        {
            return None;
        }
        let overlay = match row.get("envName")? {
            Value::Null => None,
            v => Some(config::overlay(v.as_str()?)??),
        };
        let engine = if explicit.is_some() {
            Some(engine::Evidence::read(row)?)
        } else {
            None
        };
        Some(Self {
            profiles: match row.get("composeProfiles") {
                None => Vec::new(),
                Some(values) => values
                    .as_array()?
                    .iter()
                    .map(|v| v.as_str().map(settings::trim))
                    .collect::<Option<Vec<_>>>()?
                    .into_iter()
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect(),
            },
            base: base.to_owned(),
            overlay,
            pinned: row.get("pinnedComposeBase").is_some(),
            freshness: super::freshness::Record::read(&row["envFingerprint"]),
            engine,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(branch: &str, id: &str) -> Value {
        json!({"composeProject":format!("orchard--{branch}"),"launchBranch":branch,"launchComposeBase":"orchard","updatedAt":"2026-01-10T12:00:01Z","launchId":id})
    }

    #[test]
    fn old_labels_are_evidence_only_for_the_exact_copy() {
        let view = View {
            branch: Some("blue".into()),
            explicit: None,
        };
        let old = |name: &str| json!({"composeProject":name,"updatedAt":"2020-01-01T00:00:00Z"});
        let doc = |rows: Vec<Value>| json!({"entries":rows}).to_string();
        let inventory = |raw: &str| {
            view.project_for(Some(raw), Some("orchard"))
                .map(|(doc, _)| doc["entries"].clone())
        };
        let target = old("orchard--blue");
        let sibling = old("orchard--green");
        let mixed = doc(vec![old("orchard"), row("red", "new"), target.clone()]);
        let projected = inventory(&mixed).unwrap();
        assert_eq!(projected.as_array().unwrap().len(), 1);
        assert_eq!(projected[0]["launchBranch"], "blue");
        assert!(view.project(Some(&mixed)).is_none());
        assert_eq!(inventory(&doc(vec![sibling.clone()])), Some(json!([])));
        assert_eq!(
            inventory(&doc(vec![sibling.clone(), row("blue", "new")])),
            Some(json!([row("blue", "new")]))
        );
        let mut collision = sibling;
        collision["launchBranch"] = json!("blue");
        let exact = doc(vec![collision.clone(), target.clone()]);
        assert_eq!(
            inventory(&exact).unwrap()[0]["composeProject"],
            "orchard--blue"
        );
        let mut renamed = target.clone();
        renamed["pinnedComposeBase"] = json!("renamed");
        for rows in [
            vec![collision],
            vec![renamed],
            vec![old("orchard--")],
            vec![old("orchards--blue")],
            vec![target.clone(), target],
        ] {
            assert!(inventory(&doc(rows)).is_none());
        }
    }

    #[test]
    fn branch_mutation_preserves_new_siblings_and_refuses_a_new_target() {
        let view = View {
            branch: Some("blue".into()),
            explicit: Some("orchard--blue".into()),
        };
        let doc = |rows: Vec<Value>| json!({"entries":rows}).to_string();
        let staged = doc(vec![row("blue", "ours")]);
        let current = doc(vec![row("red", "new"), row("blue", "ours")]);
        let original = doc(vec![row("blue", "old"), row("red", "old")]);
        assert!(view.matches(Some(&current), Some(&staged)).is_some());
        let restored = view.restore(&current, Some(&original)).unwrap();
        let read: Value = serde_json::from_str(&restored).unwrap();
        assert_eq!(
            read["entries"],
            json!([row("blue", "old"), row("red", "new")])
        );
        let replaced = doc(vec![row("blue", "new")]);
        assert!(view.matches(Some(&replaced), Some(&staged)).is_none());
        let mut collision = row("red", "other");
        collision["composeProject"] = json!("orchard--blue");
        assert!(view.matches(Some(&doc(vec![collision])), None).is_none());
        assert!(view.matches(Some(&doc(vec![])), None).is_none());
        let sibling = doc(vec![row("red", "other")]);
        assert!(view.matches(Some(&sibling), None).is_some());
        assert!(
            view.matches(
                Some(&doc(vec![row("red", "other"), row("red", "dup")])),
                None
            )
            .is_none()
        );
    }
}
