//! Resolve the same generated files as startup, without consulting a
//! running service or changing any launch, usage or installer state.
use super::super::managed::StoredEnvironment;
use super::*;
use crate::saved::Record;
use std::{path::PathBuf, process::Command};

pub(in crate::compose) struct Model {
    selection: Selection,
    name: Option<String>,
    generated: Vec<Generated>,
    cache: Cache,
    references: StoredEnvironment,
    internal: (PathBuf, Option<Record>),
}
impl Model {
    pub fn prepare(selection: Selection, signal: &AtomicUsize) -> Option<Self> {
        ordinary(&selection)?;
        let name = selection.target(&selection.client(signal), None).ok()?.name;
        let cache = Cache::prepare(
            &selection,
            &[],
            crate::project::directories::Access::Existing,
        )?;
        let internal = foreground::internal_store(
            &selection.project.dir,
            selection.instance.branch.as_deref(),
        )?;
        let saved = if inputs::absent(&internal) {
            None
        } else {
            Some(Record::registry(&internal, 16 * 1024 * 1024)?)
        };
        let generated = if selection.yaml.get("services")?.as_mapping()?.is_empty() {
            Vec::new()
        } else {
            metadata::render(&selection, &selection.log_project()?)?.prepare(&selection)?
        };
        let references = StoredEnvironment::read(&selection)?;
        for file in &generated {
            file.ready()?;
        }
        Some(Self {
            selection,
            name,
            generated,
            cache,
            references,
            internal: (internal, saved),
        })
    }
    pub fn command(&mut self, cmd: &Invocation, signal: &AtomicUsize) -> Option<Command> {
        let selection = &self.selection;
        let check = || selection.recheck(cmd, signal);
        check()?;
        self.cache.publish(check)?;
        for file in &mut self.generated {
            file.publish_checked(check).ok()?;
        }
        self.current(cmd, signal)?;
        let mut docker = selection.client(signal).compose(self.name.as_deref());
        let mut files = self
            .generated
            .iter()
            .map(|g| g.path.clone())
            .collect::<Vec<_>>();
        if self.internal.1.is_some() {
            files.insert(files.len().saturating_sub(1), self.internal.0.clone());
        }
        self.cache.paths(&mut files)?;
        if let Some(path) = &self.references.path {
            files.push(path.to_owned());
        }
        for path in files {
            docker.arg("-f").arg(path);
        }
        docker
            .envs(&self.references.values)
            .args(["--profile", "*", "config", "--format", "json"]);
        Some(docker)
    }
    pub fn current(&self, cmd: &Invocation, signal: &AtomicUsize) -> Option<()> {
        self.selection.recheck(cmd, signal)?;
        ordinary(&self.selection)?;
        if let Some(saved) = &self.internal.1 {
            saved.registry_unchanged()?;
        } else if !inputs::absent(&self.internal.0) {
            return None;
        }
        for file in &self.generated {
            file.current()?;
        }
        self.cache.current(&self.selection)?;
        self.references.current(&self.selection)
    }
}
