//! Bind the shared mount plan to the exact document submitted to the runtime.
mod prepare;
pub(super) use prepare::Prepared;

use super::input;
use crate::{
    project::{Project, directories::Mounts},
    saved::Directory,
};
use serde_yaml_ng::Value;
use std::collections::BTreeMap;

#[derive(Default, PartialEq)]
pub(super) struct Plan {
    original: Option<String>,
    mounts: Mounts,
}

impl Plan {
    pub(super) fn read(project: &Project, settings: &serde_json::Value) -> Option<Self> {
        let Some(items) = settings.get("localDirectories") else {
            return Some(Self::default());
        };
        if items.as_array()?.is_empty() {
            return Some(Self::default());
        }
        let (digest, doc) = input::document(project)?;
        Some(Self {
            original: Some(digest),
            mounts: Mounts::resolve(
                project,
                items,
                &doc,
                crate::project::directories::Access::CreateLeaf,
            )?,
        })
    }
    pub(super) fn bind(&mut self, first: &Self) -> Option<()> {
        (self.original == first.original).then_some(())?;
        self.mounts.bind(&first.mounts)
    }
    pub(super) fn current(&self, project: &Project) -> Option<()> {
        self.mounts.directories().current(project)
    }
    pub(super) fn ready(&self) -> bool {
        self.mounts.directories().missing().next().is_none()
    }
    pub(super) fn apply(&self, original: &str, doc: &mut Value) -> Option<()> {
        if self
            .original
            .as_deref()
            .is_some_and(|expected| expected != original)
        {
            return None;
        }
        self.mounts.apply(doc)
    }
}

// TypeScript uses this file only for notices. It cannot authorize a mount
// or identify a running VM. Update a single instance after a confirmed start.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct History {
    version: u8,
    instances: BTreeMap<String, Vec<String>>,
}

pub(super) enum Visit {
    Start,
    Running,
    Restart,
}

impl Plan {
    pub(super) fn remember(
        &self,
        project: &Project,
        branch: Option<&str>,
        visit: Visit,
        current: impl Fn() -> Option<()>,
    ) -> Option<&'static str> {
        use crate::saved::Record;
        const LIMIT: usize = 128 * 1024;
        let path = project.dir.join(".internal/native-local-directories.json");
        let key = branch.unwrap_or_default();
        let signature = self.mounts.signature();
        let before = if crate::inputs::absent(&path) {
            if signature.is_empty() {
                return None;
            }
            None
        } else {
            Some(Record::read(&path, LIMIT)?)
        };
        let mut history: History = match &before {
            Some(record) => serde_json::from_slice(record.contents()).ok()?,
            None => History {
                version: 1,
                instances: BTreeMap::new(),
            },
        };
        if history.version != 1
            || history
                .instances
                .get(key)
                .map(Vec::as_slice)
                .unwrap_or_default()
                == signature
        {
            return None;
        }
        current()?;
        if matches!(visit, Visit::Running) {
            return Some(
                "localDirectories: the declared directories changed since this run started; run hack restart to apply them.",
            );
        }
        let dir = Directory::hold(path.parent()?, true)?;
        history.instances.insert(key.to_owned(), signature);
        let mut bytes = serde_json::to_vec_pretty(&history).ok()?;
        bytes.push(b'\n');
        if bytes.len() > LIMIT {
            return None;
        }
        let name = c"native-local-directories.json";
        let check = || {
            current()?;
            dir.check()?;
            match &before {
                None => crate::inputs::absent(&path).then_some(()),
                Some(record) => record.unchanged(),
            }
        };
        let validate = || check().ok_or_else(|| std::io::ErrorKind::InvalidData.into());
        if before.is_some() {
            dir.replace(name, &bytes, validate).ok()?;
        } else {
            dir.create_record(name, &bytes, validate).ok()?;
        }
        matches!(visit, Visit::Restart)
            .then_some("localDirectories: this restart applies the changed declared directories.")
    }
}
