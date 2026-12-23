use super::registry::{canonical, missing};
use super::*;
use crate::{
    compose::{inventory::Projects, resource},
    project,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Orphan {
    pub project: String,
    pub working_dir: PathBuf,
    pub reason: &'static str,
    pub container_ids: Vec<String>,
}
fn reason(dir: &Path) -> Option<&'static str> {
    if missing(dir) {
        Some("missing working dir")
    } else if missing(&dir.join("docker-compose.yml")) {
        Some("missing compose file")
    } else {
        None
    }
}
pub(super) fn candidates(
    list: Projects,
    registry: &Registry,
    filter: Option<&str>,
) -> Result<Vec<Orphan>, String> {
    let mut bases = BTreeMap::new();
    let mut result = vec![];
    for (project, services) in list {
        let base = project.split("--").next().unwrap_or_default();
        let key = project::slug(base).unwrap_or_else(|| project.clone());
        if filter.is_some_and(|s| s != key) {
            continue;
        }
        if bases
            .insert(key.clone(), base.to_owned())
            .is_some_and(|s| s != base)
        {
            return Err(ambiguous(&key));
        }
        let Some(dir) = services
            .values()
            .flatten()
            .next()
            .and_then(|c| c.dir.as_deref())
        else {
            continue;
        };
        let aggregate = canonical(dir);
        let mut ids = vec![];
        for c in services.values().flatten() {
            if c.id.is_empty() || c.labels["hack.lifecycle.process"] == "true" {
                continue;
            }
            if c.dir.as_deref().map(canonical).as_ref() != Some(&aggregate) {
                return Err(ambiguous(&key));
            }
            ids.push(c.id.clone());
        }
        if registry
            .allowed
            .get(&key)
            .is_some_and(|dirs| !dirs.contains(&aggregate))
        {
            return Err(ambiguous(&key));
        }
        if let Some(reason) = reason(dir)
            && !ids.is_empty()
        {
            result.push(Orphan {
                project,
                working_dir: dir.to_owned(),
                reason,
                container_ids: ids,
            });
        }
    }
    Ok(result)
}

pub(super) fn remove(
    engine: &Engine<'_>,
    orphans: &[Orphan],
    daemon: Option<&str>,
) -> Result<(), String> {
    if orphans.is_empty() {
        return Ok(());
    }
    let changed = || {
        "Docker project ownership changed during pruning. Inspect the remaining projects."
            .to_string()
    };
    if daemon.is_none() || engine.daemon().as_deref() != daemon {
        return Err(changed());
    }
    let mut seen = BTreeSet::new();
    let mut ids = vec![];
    for group in orphans {
        if reason(&group.working_dir) != Some(group.reason) {
            return Err(changed());
        }
        for id in &group.container_ids {
            if !resource::container_id(id) {
                return Err(changed());
            }
            if seen.insert(id) {
                ids.push(id.as_str());
            }
        }
    }
    for chunk in ids.chunks(50) {
        let mut args = vec!["rm", "-f"];
        args.extend_from_slice(chunk);
        if engine.read(&args).is_none() {
            return Err("Docker did not confirm removal. Inspect the remaining containers.".into());
        }
    }
    Ok(())
}
