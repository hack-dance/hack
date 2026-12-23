//! Serialize a selected project instance with both controller generations.
//! Abort is conditional on the complete entry the failing operation wrote.
//! An adoption rotates the cleanup epoch even when it keeps the owner token.
mod fingerprint;
pub(super) mod hygiene;
mod launch;
mod native;
#[cfg(direct_authored)]
pub(super) use launch::resolved;
pub(super) use launch::runner;
mod journal;
mod singleton;
mod tmux;

use super::{definition::CommandSpec, *};
use crate::{
    compose::{lifecycle_records, managed::Values, supervisor},
    inputs, process,
    registry_lock::{Claim, wait},
    saved::{Directory, Record},
};
use std::{
    cell::{Cell, RefCell},
    ffi::CString,
    path::Path,
};

/// The host process controller is shared by Compose and Direct VM.
pub(super) struct ProcessContext<'a> {
    pub checkout: &'a crate::project::Project,
    pub base: &'a str,
    pub branch: Option<&'a str>,
    pub project: &'a str,
    pub config: &'a Value,
    pub up: &'a [CommandSpec],
    pub processes: &'a [CommandSpec],
    pub overlay: Option<&'a str>,
    pub signal: &'a AtomicUsize,
    pub engine: crate::config::Engine,
    pub quiet: bool,
    pub verify: &'a dyn Fn() -> Result<(), Error>,
}

impl Scope<'_> {
    pub(super) fn processes<'a>(
        &'a self,
        verify: &'a dyn Fn() -> Result<(), Error>,
    ) -> ProcessContext<'a> {
        ProcessContext {
            checkout: &self.selection.project,
            base: self.base,
            project: self.project,
            branch: self.selection.instance.branch.as_deref(),
            overlay: self.selection.environment.overlay.as_deref(),
            config: &self.selection.compose.settings,
            up: &self.hooks.up,
            processes: &self.hooks.processes,
            engine: crate::config::Engine::Compose,
            quiet: self.cmd.flag("json"),
            signal: self.signal,
            verify,
        }
    }
}

#[derive(Default)]
pub(super) struct Controller {
    entry: RefCell<Option<Value>>,
    created: Cell<bool>,
    decided: Cell<bool>,
}

struct Lease<'a> {
    owner: &'a Controller,
    dir: &'a Path,
    project: &'a str,
    signal: &'a AtomicUsize,
    folder: &'a Directory,
    claim: Claim<'a>,
    verify: &'a dyn Fn() -> Result<(), Error>,
}

fn current(dir: &Path, project: &str) -> Option<Option<Value>> {
    Some(
        lifecycle_records(dir)?
            .into_iter()
            .find(|row| row["composeProject"] == project),
    )
}

fn refused() -> Error {
    Error::Reported("E_LIFECYCLE_FAILED","Lifecycle supervisor did not confirm this command. Check hack host ps and retry hack down before starting it again.".into())
}

impl Controller {
    pub(super) fn prepare(
        selection: &Selection,
        cmd: &Invocation,
        persistent: bool,
    ) -> Option<Self> {
        let entry = current(&selection.project.dir, &selection.log_project()?)?;
        if let Some(row) = &entry
            && ((cmd.path == "up" && !persistent)
                || (row["backend"] != "supervisor"
                    && !(row["backend"] == "tmux" && tmux::matches(row, selection)?))
                || row["ownershipToken"].as_str()?.is_empty())
        {
            return None;
        }
        Some(Self {
            entry: RefCell::new(entry),
            ..Self::default()
        })
    }

    pub(super) fn active(&self) -> bool {
        self.entry.borrow().is_some()
    }

    pub(super) fn check(&self, scope: &Scope) -> Option<()> {
        self.unchanged(&scope.selection.project.dir, scope.project)
    }
    fn unchanged(&self, dir: &Path, project: &str) -> Option<()> {
        (current(dir, project)? == *self.entry.borrow()).then_some(())
    }

    fn locked(
        &self,
        scope: &Scope,
        signal: &AtomicUsize,
        verify: &dyn Fn() -> Result<(), Error>,
        run: impl FnOnce(&Lease) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.with_lease(
            &scope.selection.project.dir,
            scope.project,
            signal,
            verify,
            run,
        )
    }

    fn with_lease(
        &self,
        dir: &Path,
        project: &str,
        signal: &AtomicUsize,
        verify: &dyn Fn() -> Result<(), Error>,
        run: impl FnOnce(&Lease) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let folder =
            Directory::hold(&dir.join(".internal/lifecycle"), true).ok_or_else(conflict)?;
        let name = CString::new(format!(
            "{}.log.controller.lock",
            project.to_ascii_lowercase()
        ))
        .map_err(|_| conflict())?;
        let claim = wait::acquire(&folder, &name, signal, Duration::from_secs(40))
            .map_err(|_| conflict())?;
        let lease = Lease {
            owner: self,
            dir,
            project,
            signal,
            folder: &folder,
            claim,
            verify,
        };
        lease.check()?;
        run(&lease)
    }

    pub(super) fn stop(
        &self,
        scope: &Scope,
        verify: impl Fn() -> Result<(), Error>,
    ) -> Result<(), Error> {
        if !self.active() {
            return Ok(());
        }
        self.locked(scope, scope.signal, &verify, |lease| lease.stop())
    }

    pub(super) fn abort(&self, scope: &Scope) -> Result<(), Error> {
        // A user interrupt cancels launch, but must not prevent cleanup of
        // its own receipt. No checkout command or container action is retried.
        if !self.created.get() || !self.active() {
            return Ok(());
        }
        self.locked(scope, &AtomicUsize::new(0), &|| Ok(()), |lease| {
            lease.stop()
        })
    }
}
impl Lease<'_> {
    fn recorded(&self, name: &str) -> bool {
        self.owner
            .entry
            .borrow()
            .as_ref()
            .and_then(|r| r["processes"].as_array())
            .is_some_and(|processes| processes.iter().any(|p| p["name"] == name))
    }
    fn check(&self) -> Result<(), Error> {
        self.check_owner()?;
        (self.verify)()?;
        self.check_owner()
    }
    fn check_owner(&self) -> Result<(), Error> {
        self.claim.owns().ok_or_else(conflict)?;
        self.owner
            .unchanged(self.dir, self.project)
            .ok_or_else(conflict)
    }
    fn stop(&self) -> Result<(), Error> {
        let Some(row) = self.owner.entry.borrow().clone() else {
            return Ok(());
        };
        if row["backend"] == "tmux" {
            self.retire_mux(&row).ok_or_else(||Error::compose("Could not confirm shutdown of the owned tmux session. The ownership record was retained. Inspect hack host ps before retrying hack down."))?;
        } else {
            supervisor::stop(self.dir, &row, self.signal, || self.check().ok()).ok_or_else(
                || {
                    Error::compose(concat!(
                        "Lifecycle supervisor stop was not confirmed. ",
                        "The ownership record was retained. Retry hack down."
                    ))
                },
            )?;
        }
        self.check()?;
        self.save(None)?;
        self.owner.created.set(false);
        Ok(())
    }
}
