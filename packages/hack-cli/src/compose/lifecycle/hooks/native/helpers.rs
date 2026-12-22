//! Start named processes after the helper claims. Retire their session
//! before releasing the last holder. A failed start only undoes additions.
use super::*;
use crate::shared_host::{Helpers, Ownership};
use std::cell::RefCell;

pub(super) struct Shared {
    helpers: Helpers,
    selected: RefCell<Option<Ownership>>,
}

impl Shared {
    pub fn prepare(
        config: &Value,
        name: &str,
        starting: bool,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let helpers = Helpers::prepare(config, name, !starting).ok()?;
        // The launch has not been admitted yet. Do not create a registry,
        // lock a helper or acquire a claim until all before steps finish.
        let selected = if starting {
            None
        } else {
            helpers.ownership(signal).ok()?
        };
        Some(Self {
            helpers,
            selected: RefCell::new(selected),
        })
    }
    pub fn active(&self) -> bool {
        self.helpers.active()
    }
    pub fn current(&self, signal: &AtomicUsize) -> bool {
        if self.selected.borrow().is_some() {
            return self.receipt(None, signal).is_some();
        }
        !self.helpers.superseded()
    }
    pub fn receipt(&self, process: Option<String>, signal: &AtomicUsize) -> Option<Option<String>> {
        if !self.active() {
            return Some(process);
        }
        let selected = self.selected.borrow();
        let live = self.helpers.ownership(signal).ok()?;
        if live.as_ref() != selected.as_ref() {
            return None;
        }
        Some(Some(crate::compose::resource::digest(&(
            process,
            selected.as_ref()?,
        ))?))
    }
}

impl Session {
    pub(super) fn start_helpers(
        &self,
        signal: &AtomicUsize,
        current: &dyn Fn() -> Result<(), HookFailure>,
    ) -> Result<(), HookFailure> {
        if !self.shared.active() {
            return Ok(());
        }
        current()?;
        let helpers = &self.shared.helpers;
        helpers
            .start(
                &self.project.root,
                &self.env,
                signal,
                !matches!(self.output, Output::Separate),
            )
            .map_err(|_| HookFailure::Helper)?;
        if processes::selected(&self.definition) {
            helpers.session(signal).map_err(|_| HookFailure::Helper)?;
        }
        self.shared
            .selected
            .replace(helpers.ownership(signal).map_err(|_| HookFailure::Helper)?);
        current()
    }
}

impl NativeHooks {
    pub(crate) fn abort_start(&self, cleanup: impl FnOnce() -> Option<()>) -> Option<()> {
        let Some(s) = self.legacy() else {
            return cleanup();
        };
        s.shared
            .helpers
            .abort_native(s.shared.selected.borrow().as_ref(), || cleanup().is_some())
            .then_some(())
    }
    pub(crate) fn mark_stopping(
        &self,
        signal: &AtomicUsize,
        run: &crate::saved::direct::Run,
    ) -> Option<()> {
        let Some(s) = self.legacy().filter(|s| s.shared.active()) else {
            return Some(());
        };
        let mut known = s.shared.selected.borrow_mut();
        s.shared
            .helpers
            .begin_stop(signal, Some((known.as_mut()?, &run.run, &run.owner)))
            .ok()
    }
    pub(crate) fn release_helpers(&self, validate: impl Fn() -> Option<()>) -> Option<()> {
        let Some(s) = self.legacy().filter(|s| s.shared.active()) else {
            return Some(());
        };
        let selected = s.shared.selected.borrow();
        s.shared
            .helpers
            .release_native_if(
                !matches!(s.output, Output::Separate),
                selected.as_ref()?,
                &validate,
            )
            .ok()
    }
    /// After a stopped VM, never adopt an operation from a later start or
    /// deliver the old hooks again. Only the marked helper ledger can remain.
    pub(crate) fn retry_helpers(
        &self,
        run: &crate::saved::direct::Run,
        acknowledged: impl Fn() -> Option<()>,
    ) -> Result<(), HookFailure> {
        let Some(s) = self.legacy() else {
            return Ok(());
        };
        let controller = &s.processes.controller;
        if controller.active() {
            return Err(HookFailure::Process);
        }
        if !s.shared.active() {
            return Ok(());
        }
        let known = s.shared.selected.borrow();
        let known = known.as_ref().ok_or(HookFailure::Helper)?;
        if !known
            .pending(&run.run, &run.owner)
            .ok_or(HookFailure::Helper)?
        {
            return Ok(());
        }
        self.release_helpers(|| {
            acknowledged()?;
            controller.vacant(&s.project.dir, &s.name, known.session_bound())
        })
        .ok_or(HookFailure::Helper)
    }
}
