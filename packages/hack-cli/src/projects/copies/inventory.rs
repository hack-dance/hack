//! Match Compose labels within one checkout. In particular, two checkouts
//! can have the same Compose name, and several generations can still have
//! containers. A project name alone proves neither identity.
use super::*;
use crate::compose::inventory::CopyMember;
use indexmap::IndexSet;

pub(super) struct Inventory(IndexMap<PathBuf, IndexMap<String, Observation>>);
impl Inventory {
    pub fn new(rows: Vec<CopyMember>) -> Self {
        let mut grouped = IndexMap::<PathBuf, IndexMap<String, Observation>>::new();
        for row in rows {
            let owner = grouped.entry(select::canonical(&row.dir)).or_default();
            let observed = owner.entry(row.project).or_default();
            let state = container(&row.state, &row.status);
            observed.add(&row.service, state);
        }
        for projects in grouped.values_mut() {
            projects.sort_by(|a, _, b, _| output::locale_cmp(a, b))
        }
        Self(grouped)
    }
    pub fn matches(
        &self,
        checkout: &Checkout,
        inputs: &Inputs,
    ) -> IndexMap<Option<String>, Observation> {
        let mut found = IndexMap::new();
        if self.0.is_empty() {
            return found;
        }
        if inputs.authored {
            let store = checkout.dir.join(".internal/native-compose");
            let generations: IndexSet<_> = self
                .0
                .keys()
                .filter_map(|path| {
                    let suffix = path.strip_prefix(&store).ok()?;
                    let mut parts = suffix.iter();
                    let key = parts.next()?.to_str()?;
                    if !digest(key) || parts.next()? != "generations" {
                        return None;
                    }
                    let generation = parts.next()?.to_str()?;
                    (parts.next().is_none() && !generation.is_empty() && lower_hex(generation))
                        .then_some(key)
                })
                .collect();
            for key in generations {
                let source = store.join(key);
                let Some((name, instance)) = generation(&source, &checkout.root, key) else {
                    continue;
                };
                for (path, projects) in &self.0 {
                    if path
                        .parent()
                        .is_some_and(|p| p == source.join("generations"))
                        && path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(lower_hex)
                        && let Some(items) = projects.get(&name)
                    {
                        let observed = found
                            .entry(instance.clone())
                            .or_insert_with(Observation::default);
                        for (key, state) in &items.services {
                            observed.add(key, state.clone())
                        }
                    }
                }
            }
        } else {
            let base = &inputs.base;
            for path in [&checkout.root, &checkout.dir] {
                for (name, items) in self.0.get(path).into_iter().flatten() {
                    if name == base {
                        found.insert(None, items.clone());
                    } else if let Some(instance) = name
                        .strip_prefix(base)
                        .and_then(|s| s.strip_prefix("--"))
                        .filter(|s| !s.is_empty())
                    {
                        found.insert(Some(instance.to_owned()), items.clone());
                    }
                }
            }
        }
        found
    }
}
fn generation(source: &Path, root: &Path, key: &str) -> Option<(String, Option<String>)> {
    let record = saved::Record::read(
        &source.join("receipt.json"),
        hack_config_compiler::MAX_INPUT_BYTES,
    )?;
    let data: Value = serde_json::from_slice(record.contents()).ok()?;
    let identity = &data["identity"];
    let instance: Option<String> =
        serde_json::from_value(identity.get("instance")?.clone()).ok()?;
    let name = super::super::checkout::instance_name(root, instance.as_deref())?;
    if identity["checkoutRoot"] != root.to_str()?
        || identity["composeProject"] != name
        || name != format!("hack-nc-{}", &key[..32])
    {
        return None;
    }
    record.unchanged()?;
    Some((name, instance))
}
fn container(raw: &str, status: &str) -> String {
    let state = raw.to_ascii_lowercase();
    if state == "exited"
        && let Some((code, _)) = status
            .strip_prefix("Exited (")
            .and_then(|s| s.split_once(')'))
        && let Ok(code) = code.parse::<u32>()
    {
        return format!("exited ({code})");
    }
    if state == "running"
        && let Some((_, health)) = status
            .trim_end()
            .strip_suffix(')')
            .and_then(|s| s.rsplit_once('('))
    {
        let health = health.strip_prefix("health: ").unwrap_or(health);
        if matches!(health, "healthy" | "unhealthy" | "starting") {
            return health.into();
        }
    }
    if state.is_empty() {
        "unknown".into()
    } else {
        state
    }
}
