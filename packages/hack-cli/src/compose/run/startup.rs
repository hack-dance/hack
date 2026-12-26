//! Prepare the same generated files as one-off run. A detached service
//! change keeps the reference file locked through both Compose phases.
use super::*;
use crate::{
    compose::lifecycle::locks::{Claims, Held},
    compose::managed::{ServiceValues, Values},
    saved::Directory,
};
use std::path::PathBuf;

pub(in crate::compose) struct Startup {
    pub cache: Cache,
    usage: Option<Update>,
    pub(in crate::compose) internal: Internal,
    generated: Vec<Generated>,
    references: References,
    foreground: Option<Generated>,
    exclude: Option<Addition>,
    pub current: ServiceValues,
    remote: Option<crate::compose::remotes::lifecycle::Layout>,
}

impl Startup {
    pub fn prepare(
        selection: &Selection,
        requested: &[&str],
        project: &str,
        signal: &AtomicUsize,
    ) -> Option<Result<Self, Error>> {
        ordinary(selection)?;
        let generated = metadata::render(selection, project)?.prepare(selection)?;
        let internal = Internal::prepare(selection)?;
        let references = match References::prepare(selection)? {
            Ok(references) => references,
            Err(error) => return Some(Err(error)),
        };
        let mut current: ServiceValues = requested
            .iter()
            .map(|name| (name.to_string(), Values::new()))
            .collect();
        if !current.is_empty() {
            selection.environment.compose_bindings(
                &selection.globals,
                |service, key, value, _| {
                    if let Some(values) = current.get_mut(service) {
                        values.insert(key.to_owned(), value.to_owned());
                    }
                    Some(())
                },
            )?;
        }
        let usage = selection.usage()?;
        let exclude = Addition::for_selection(&selection.project, signal)?;
        for file in generated.iter().chain(references.file.iter()) {
            file.ready()?;
        }
        internal.recheck(selection)?;
        Some(Ok(Self {
            cache: Cache::prepare(
                selection,
                requested,
                crate::project::directories::Access::CreateLeaf,
            )?,
            usage,
            remote: None,
            internal,
            generated,
            references,
            foreground: None,
            exclude,
            current,
        }))
    }
    pub fn remote(
        &mut self,
        choices: &crate::compose::remotes::lifecycle::Targets,
        selection: &Selection,
        cmd: &Invocation,
        signal: &AtomicUsize,
        check: impl Fn() -> Option<()>,
    ) -> Result<(), Error> {
        if choices.enabled() {
            self.remote =
                Some(choices.layout(selection, cmd, signal, &mut self.references.env, check)?);
        }
        Ok(())
    }
    pub fn targets(&self) -> &[String] {
        self.remote.as_ref().map_or(&[], |r| r.targets.as_slice())
    }
    pub fn inactive(&self) -> &[String] {
        self.remote.as_ref().map_or(&[], |r| r.inactive.as_slice())
    }
    pub fn attached_service(&mut self, selection: &Selection) -> Option<()> {
        if self.references.compose_file().is_some()
            && let Some(file) = &self.references.file
        {
            self.foreground = Some(file.foreground_env(&selection.project.dir)?)
        }
        Some(())
    }
    pub fn configure(
        &mut self,
        selection: &Selection,
        cmd: &Invocation,
        signal: &AtomicUsize,
        check: impl Fn() -> Option<()>,
    ) -> Option<()> {
        check()?;
        if let Some(update) = self.usage.take() {
            update.record_if_active(signal).ok()?;
        }
        if let Some(exclude) = self.exclude.take() {
            exclude.publish(signal).ok()?;
        }
        check()?;
        wait_environment(selection, signal)?;
        check()?;
        self.internal.publish(selection, cmd, signal)?;
        check()
    }
    pub fn publish(&mut self, check: impl Fn() -> Option<()>) -> Option<()> {
        check()?;
        if let Some(plan) = &mut self.remote {
            plan.file.publish_checked(&check).ok()?;
        }
        self.cache.publish(&check)?;
        for file in &mut self.generated {
            file.publish_checked(&check).ok()?;
        }
        check()
    }

    pub fn paths(&self) -> Option<Vec<PathBuf>> {
        let mut files: Vec<_> = self
            .generated
            .iter()
            .map(|file| file.path.clone())
            .collect();
        if let Some(path) = self.internal.path() {
            files.insert(files.len().checked_sub(1)?, path.to_owned());
        }
        self.cache.paths(&mut files)?;
        if let Some(alias) = &self.foreground {
            files.push(alias.path.clone());
        } else if let Some(path) = self.references.compose_file() {
            files.push(path.to_owned());
        }
        if let Some(plan) = &self.remote {
            files.push(plan.file.path.clone())
        }
        Some(files)
    }
    pub fn environment(&self) -> &Values {
        &self.references.env
    }
    pub fn valid(&self, selection: &Selection, lock: Option<&dyn Held>) -> Option<()> {
        if let Some(claim) = lock {
            claim.check()?;
        }
        check_config(selection, lock.is_some())?;
        self.internal.recheck(selection)?;
        self.internal.current()?;
        self.cache.current(selection)?;
        for file in &self.generated {
            file.current()?;
        }
        if let Some(alias) = &self.foreground {
            alias.current()?;
        }
        if let Some(plan) = &self.remote {
            plan.file.current()?
        }
        self.references.current(selection)
    }

    pub fn with_references<T>(
        &mut self,
        selection: &Selection,
        signal: &AtomicUsize,
        check: impl Fn() -> Option<()>,
        run: impl FnOnce(&Self, Option<&dyn Held>) -> T,
    ) -> Option<T> {
        if let Some(file) = &mut self.references.file {
            check()?;
            let parent = Directory::hold(&selection.project.dir, false)?;
            parent.ensure_child(c".internal").ok()?;
            let dir = Directory::hold(&selection.project.dir.join(".internal"), false)?;
            let claim = Claims::acquire(&dir, vec![c"compose.env.override.yml.lock"], signal)?;
            check()?;
            claim.check()?;
            file.accept_published_references()?;
            file.publish_checked(|| {
                parent.check()?;
                claim.check()?;
                check()
            })
            .ok()?;
            if let Some(alias) = &mut self.foreground {
                alias
                    .publish_checked(|| {
                        parent.check()?;
                        claim.check()?;
                        file.current()?;
                        check()
                    })
                    .ok()?;
            }
            self.valid(selection, Some(&claim))?;
            Some(run(self, Some(&claim)))
        } else {
            self.valid(selection, None)?;
            Some(run(self, None))
        }
    }
}
