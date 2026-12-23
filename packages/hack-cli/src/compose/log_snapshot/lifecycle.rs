//! Select the project log once. State names distinguish persistent processes
//! from Compose services, but the process paths in state are never opened.
mod tail;
pub(super) use tail::Tail;

use super::Selection;
use crate::{inputs, project, saved, settings};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::atomic::AtomicUsize,
};

pub(super) struct Record<'a> {
    pub timestamp: &'a str,
    pub service: &'a str,
    pub stderr: bool,
    pub message: &'a str,
}

impl<'a> Record<'a> {
    pub fn parse(line: &'a str) -> Option<Self> {
        let mut fields = line.splitn(4, '\t');
        let timestamp = settings::trim(fields.next()?);
        let service = settings::trim(fields.next()?);
        let stderr = settings::trim(fields.next()?) == "stderr";
        let message = fields.next()?;
        (!timestamp.is_empty() && !service.is_empty()).then_some(Self {
            timestamp,
            service,
            stderr,
            message,
        })
    }
}

fn field<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    let text = settings::trim(row.get(key)?.as_str()?);
    (!text.is_empty()).then_some(text)
}

type Journal = HashMap<String, HashSet<String>>;

pub(in crate::compose) fn journal(root: &Path) -> Option<Journal> {
    Some(load(root)?.0)
}

pub(crate) fn lifecycle_records(dir: &Path) -> Option<Vec<Value>> {
    let root = dir.join(".internal/lifecycle");
    if inputs::absent(&root) {
        return Some(vec![]);
    }
    let held = saved::Directory::hold(&root, false)?;
    let records = load(&root)?.1;
    held.check()?;
    Some(records)
}

fn load(root: &Path) -> Option<(Journal, Vec<Value>)> {
    let path = root.join("state.json");
    if inputs::absent(&path) {
        // A supervisor journal is rewritten when cleared. A lost journal
        // still needs the lifecycle handler's ownership diagnostic.
        return inputs::absent(&root.join("supervisor-state")).then(|| (Journal::new(), vec![]));
    }
    let bytes = saved::private_bytes(&path, 1024 * 1024)?;
    let mut doc = hack_config_compiler::read_document(&bytes).ok()?;
    inputs::import_budget(&doc)?;
    let mut entries = Journal::new();
    for row in doc.get("entries")?.as_array()? {
        let label = field(row, "composeProject")?;
        field(row, "projectName")?;
        field(row, "sessionName")?;
        field(row, "updatedAt")?;
        if !matches!(field(row, "backend")?, "tmux" | "zellij" | "supervisor") {
            return None;
        }
        let mut names = HashSet::new();
        for process in row.get("processes")?.as_array()? {
            field(process, "windowName")?;
            field(process, "logPath")?;
            names.insert(field(process, "name")?.to_owned());
        }
        if entries.insert(label.to_owned(), names).is_some() {
            return None;
        }
    }
    Some((
        entries,
        std::mem::take(doc.get_mut("entries")?.as_array_mut()?),
    ))
}

#[derive(PartialEq)]
pub(super) struct Route<'a> {
    // None disables Docker. An empty vector asks Docker for all services.
    pub docker: Option<Vec<&'a str>>,
    log: Option<String>,
    present: bool,
}

impl<'a> Route<'a> {
    pub fn select(
        selection: &Selection,
        current: &str,
        services: &[&'a str],
        follow: bool,
        pinned: bool,
    ) -> Option<Self> {
        let dir = &selection.project.dir;
        let root = dir.join(".internal/lifecycle");
        let held = tail::directory(dir)?;
        let entries = if held.is_some() {
            journal(&root)?
        } else {
            Journal::new()
        };
        let mut name = current.to_owned();
        let mut present = !inputs::absent(&root.join(format!("{current}.log")));
        if selection.launch.selected.is_none() {
            let configured = &selection.compose.name;
            let mut legacy = project::slug(configured).unwrap_or_else(|| "project".into());
            if let Some(branch) = &selection.instance.branch {
                legacy.push_str("--");
                legacy.push_str(branch);
            }
            if current != legacy {
                // An active legacy owner can require a Docker ownership
                // probe. Leave that selection to the full resolver.
                if !entries.contains_key(current) && entries.contains_key(&legacy) {
                    return None;
                }
                // A cleared launch can leave only the old log behind.
                if !pinned && !present && !inputs::absent(&root.join(format!("{legacy}.log"))) {
                    name = legacy;
                    present = true;
                }
            } else if selection.instance.branch.is_none()
                && configured != current
                && crate::compose::target::valid(configured)
                && entries.contains_key(current)
            {
                return None;
            }
        }
        if let Some(held) = held {
            held.check()?;
        } else if !inputs::absent(&root) {
            return None;
        }
        let persistent = entries.get(&name);
        let available = persistent.is_some() || present || follow;
        let compose: Vec<_> = services
            .iter()
            .copied()
            .filter(|service| {
                !available
                    || (!persistent.is_some_and(|p| p.contains(*service))
                        && selection.compose.services.iter().any(|s| s == service))
            })
            .collect();
        Some(Self {
            docker: (services.is_empty() || !compose.is_empty()).then_some(compose),
            log: available.then_some(name),
            present,
        })
    }

    pub fn open(
        &self,
        selection: &Selection,
        count: f64,
        signal: &AtomicUsize,
    ) -> Option<Option<Tail>> {
        let Some(name) = &self.log else {
            return Some(None);
        };
        if count.fract() != 0. || !(0.0..=9_007_199_254_740_991.0).contains(&count) {
            return None;
        }
        Tail::open(&selection.project, name, self.present, count as u64, signal).map(Some)
    }
}
