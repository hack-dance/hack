//! Keep the per-instance operation separate from the per-helper claim.
//! A failed start may release only its own new holds, and only if no later
//! start or shutdown has superseded it. Down also sees removed config entries.
use super::{
    Failure, Helper, Id, LOCK, STATE, name_valid, saved_dir,
    store::{self, Locked, Slot},
};
use crate::{inputs, process::uuid, project::registration};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
    time::Duration,
};

mod native;
pub(crate) use native::Ownership;

type Result<T> = std::result::Result<T, String>;
const SUPERSEDED: &str =
    "A concurrent hack down released this instance's shared helpers. Run hack up again.";
const MAX: usize = 256;

impl From<Failure> for String {
    fn from(value: Failure) -> Self {
        value.message()
    }
}
fn token() -> Result<String> {
    uuid().map_err(|_| STATE.message())
}

#[derive(Default)]
pub(crate) struct Helpers(Option<Box<Instance>>);
struct Instance {
    config: Vec<Helper>,
    home: PathBuf,
    holder: String,
    generation: RefCell<Option<String>>,
    operation: RefCell<Option<Operation>>,
    keep: Cell<bool>,
}
struct Operation {
    name: String,
    prior: Vec<Id>,
    added: Vec<Id>,
    epoch: Option<String>,
}

fn acquired(slot: &Slot) -> Result<Vec<Id>> {
    let ids = slot.parse::<Vec<Id>>()?.unwrap_or_default();
    if ids.len() > MAX || !ids.iter().all(Id::valid) {
        return Err(STATE.message());
    }
    Ok(ids)
}
fn merge(ids: &mut Vec<Id>, next: &Id) {
    if !ids.contains(next) {
        ids.push(next.clone());
    }
}

impl Helpers {
    pub(crate) fn prepare(config: &Value, holder: &str, down: bool) -> Result<Self> {
        Self::prepare_in(registration::home().as_deref(), config, holder, down)
    }

    pub(crate) fn prepare_in(
        home: Option<&Path>,
        config: &Value,
        holder: &str,
        down: bool,
    ) -> Result<Self> {
        let list = config
            .pointer("/lifecycle/sharedHelpers")
            .and_then(Value::as_array);
        let configured = list.is_some_and(|a| !a.is_empty());
        if !configured && !down {
            return Ok(Self::default());
        }
        if !name_valid(holder) {
            if !configured {
                return Ok(Self::default());
            }
            return Err(
                "Shared helpers need a Compose project name of letters, digits, '.', '_' or '-'."
                    .into(),
            );
        }
        let home = home.ok_or(STATE)?.to_owned();
        let root = home.join("shared-helpers");
        if !configured
            && ["acquired.json", "operation"].iter().all(|suffix| {
                inputs::absent(&root.join(".instances").join(format!("{holder}.{suffix}")))
            })
        {
            return Ok(Self::default());
        }
        let config = list
            .into_iter()
            .flatten()
            .map(Helper::read)
            .collect::<Option<Vec<_>>>()
            .ok_or(STATE)?;
        if config.len() > MAX {
            return Err(STATE.message());
        }
        let generation = store::generation(&root, holder)?;
        Ok(Self(Some(Box::new(Instance {
            config,
            home,
            holder: holder.into(),
            generation: RefCell::new(generation),
            operation: RefCell::new(None),
            keep: Cell::new(false),
        }))))
    }
    pub(crate) fn active(&self) -> bool {
        self.0.is_some()
    }
    pub(crate) fn enabled(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|s| s.config.iter().any(Helper::enabled))
    }
    pub(crate) fn current(&self) -> Option<()> {
        if let Some(state) = &self.0 {
            state.current().ok()?;
        }
        Some(())
    }
    pub(crate) fn start(
        &self,
        project: &Path,
        env: &BTreeMap<String, String>,
        signal: &AtomicUsize,
        quiet: bool,
    ) -> Result<()> {
        let Some(state) = &self.0 else {
            return Ok(());
        };
        state.lock(signal, state.timeout(), |held| {
            state.current()?;
            let mut operation = Operation {
                name: token()?,
                prior: Vec::new(),
                added: vec![],
                epoch: None,
            };
            if let Err(error) = state.ensure(held, &mut operation, project, env, signal, quiet) {
                let _ = state.rollback(held, operation, quiet);
                return Err(error);
            }
            state.operation.replace(Some(operation));
            Ok(())
        })
    }
    pub(crate) fn session(&self, signal: &AtomicUsize) -> Result<()> {
        let Some(state) = &self.0 else {
            return Ok(());
        };
        state.lock(signal, LOCK, |held| {
            state.current()?;
            let mut operation = state.operation.borrow_mut();
            let operation = operation.as_mut().ok_or(STATE)?;
            if state.slot(held, "operation")?.text()? != Some(&operation.name) {
                return Err(SUPERSEDED.into());
            }
            let epoch = token()?;
            state.slot(held, "session-epoch")?.write(&epoch)?;
            operation.epoch = Some(epoch);
            Ok(())
        })
    }
    pub(crate) fn allow_rollback(&self) {
        if let Some(state) = &self.0 {
            state.keep.set(false);
        }
    }
    pub(crate) fn names(&self) -> Vec<String> {
        let Some(state) = &self.0 else {
            return vec![];
        };
        let mut names: Vec<_> = state.config.iter().map(|h| h.id.name.clone()).collect();
        let recorded = state.lock(&AtomicUsize::new(0), LOCK, |held| {
            acquired(&state.slot(held, "acquired.json")?)
        });
        match recorded {
            Ok(ids) => names.extend(ids.into_iter().map(|id| id.name)),
            Err(_) => names.push("recorded-helpers".into()),
        }
        names.sort();
        names.dedup();
        names
    }
    pub(crate) fn superseded(&self) -> bool {
        self.0.as_ref().is_some_and(|state| {
            state.current().is_err()
                || state.operation.borrow().as_ref().is_some_and(|operation| {
                    store::stamp(
                        &state.home.join("shared-helpers"),
                        &state.holder,
                        "operation",
                    )
                    .is_ok_and(|v| v.as_ref() != Some(&operation.name))
                })
        })
    }
    pub(crate) fn committed(&self) -> bool {
        self.0.as_ref().is_some_and(|state| state.keep.get())
    }
    pub(crate) fn keep(&self) {
        if let Some(state) = &self.0 {
            state.keep.set(true);
        }
    }
    pub(crate) fn abort(&self, cleanup: impl FnOnce() -> bool, quiet: bool) -> bool {
        self.abort_if(cleanup, quiet, None)
    }
    fn abort_if(
        &self,
        cleanup: impl FnOnce() -> bool,
        quiet: bool,
        expected: Option<&Ownership>,
    ) -> bool {
        let Some(state) = &self.0 else {
            return cleanup();
        };
        let Some(operation) = state.operation.take() else {
            return true;
        };
        state
            .lock(&AtomicUsize::new(0), LOCK, |held| {
                let mut stamp = state.slot(held, "operation")?;
                if stamp.text()? != Some(&operation.name) || state.current().is_err() {
                    return Ok(true);
                }
                if let Some(epoch) = &operation.epoch
                    && state.slot(held, "session-epoch")?.text()? != Some(epoch)
                {
                    return Ok(true);
                }
                if let Some(known) = expected
                    && state.ownership(held)? != *known
                {
                    return Ok(false);
                }
                if !cleanup() {
                    return Ok(false);
                }
                // An uncertain Compose stop retains the helper claims. Its
                // own lifecycle session still needs the checked cleanup above.
                if state.keep.get() {
                    return Ok(true);
                }
                stamp.valid()?;
                if let Some(known) = expected
                    && state.ownership(held)? != *known
                {
                    return Ok(false);
                }
                let done = state.rollback(held, operation, quiet)?;
                stamp.clear()?;
                Ok(done)
            })
            .unwrap_or(false)
    }
    pub(crate) fn stopping(&self, signal: &AtomicUsize) -> Result<()> {
        self.begin_stop(signal, None)
    }

    pub(crate) fn begin_stop(
        &self,
        signal: &AtomicUsize,
        expected: Option<(&mut Ownership, &str, &str)>,
    ) -> Result<()> {
        let Some(state) = &self.0 else {
            return Ok(());
        };
        state.lock(signal, LOCK, |held| {
            state.current()?;
            if let Some((known, run, owner)) = expected.as_ref() {
                if state.ownership(held)? != **known {
                    return Err(SUPERSEDED.into());
                }
                // A retry must validate the original stop under the instance
                // lock before it can change the generation or release a claim.
                if known.resuming_stop(run, owner)? {
                    return Ok(());
                }
            }
            state.advance(held)?;
            let mark = match expected.as_ref() {
                Some((known, run, owner)) => known.mark(
                    run,
                    owner,
                    state.generation.borrow().as_deref().ok_or(STATE)?,
                )?,
                None => format!("stopping:{}", token()?),
            };
            state.slot(held, "operation")?.write(&mark)?;
            if let Some((known, _, _)) = expected {
                // A foreground owner still has its launch operation. This
                // exact shutdown attempt now owns the next transition.
                state.operation.take();
                known.marked(state.generation.borrow().clone(), mark);
            }
            Ok(())
        })
    }
    pub(crate) fn release(&self, quiet: bool) -> Result<()> {
        let Some(state) = &self.0 else {
            return Ok(());
        };
        state.lock(&AtomicUsize::new(0),state.timeout(),|held|{
            state.current()?;

            let mut operation=state.slot(held,"operation")?;
            if !operation.text()?.is_some_and(|s|s.starts_with("stopping:")){return Err(SUPERSEDED.into());}
            let mut ledger=state.slot(held,"acquired.json")?;
            let mut targets:Vec<_>=state.config.iter().map(|h|h.id.clone()).collect();
            for id in acquired(&ledger)?{merge(&mut targets,&id);}
            state.advance(held)?;
            operation.clear()?;
            let failed=state.release_all(targets,quiet);
            if failed.is_empty(){ledger.clear()?;return Ok(());}
            ledger.json(&failed)?;
            let names=failed.iter().map(|id|id.name.as_str()).collect::<Vec<_>>().join(", ");
            Err(format!("Shared helper release incomplete: {names}. The claim was kept; inspect it and run hack down again."))
        })
    }
}

impl Instance {
    fn timeout(&self) -> Duration {
        self.config.iter().fold(LOCK, |sum, h| sum + h.timeout)
    }
    fn lock<T>(
        &self,
        signal: &AtomicUsize,
        timeout: Duration,
        run: impl FnOnce(&Locked) -> Result<T>,
    ) -> Result<T> {
        let dir = saved_dir(&self.home, ".instances")?;
        Locked::run(&dir, &self.holder, timeout, signal, |held| Ok(run(held)))?
    }
    fn slot<'a>(&self, held: &'a Locked, suffix: &str) -> super::Result<Slot<'a>> {
        held.read(
            &format!("{}.{suffix}", self.holder),
            if suffix == "acquired.json" {
                65536
            } else {
                128
            },
        )
    }
    fn advance(&self, held: &Locked) -> Result<()> {
        let generation = token()?;
        self.slot(held, "shutdown-generation")?.write(&generation)?;
        self.generation.replace(Some(generation));
        Ok(())
    }
    fn current(&self) -> Result<()> {
        if store::generation(&self.home.join("shared-helpers"), &self.holder)?
            != *self.generation.borrow()
        {
            return Err(SUPERSEDED.into());
        }
        Ok(())
    }
    fn ensure(
        &self,
        held: &Locked,
        operation: &mut Operation,
        project: &Path,
        env: &BTreeMap<String, String>,
        signal: &AtomicUsize,
        quiet: bool,
    ) -> Result<()> {
        let mut ledger = self.slot(held, "acquired.json")?;
        let mut ids = acquired(&ledger)?;
        operation.prior = ids.clone();
        for helper in &self.config {
            let name = &helper.id.name;
            if !helper.enabled() {
                if !quiet {
                    eprintln!("Shared helper \"{name}\" is disabled; not started.");
                }
                continue;
            }
            let spec = helper.spec(project, env)?;
            merge(&mut ids, &helper.id);
            if ids.len() > MAX {
                return Err(STATE.message());
            }
            ledger.json(&ids)?;
            let started = spec
                .ensure(&self.home, &self.holder, signal)
                .map_err(|f| f.start(name))?;
            if started.added {
                operation.added.push(helper.id.clone());
            }
            if !quiet {
                eprintln!(
                    "Shared helper \"{name}\" {} at http://127.0.0.1:{}.",
                    started.how, helper.id.port
                );
            }
        }
        self.current()?;
        self.slot(held, "operation")?.write(&operation.name)?;
        Ok(())
    }
    // Startup records the identity before acquiring each claim. A successful
    // rollback must not leave a later down to infer ownership from that list.
    // Keep previous entries and any claim whose release is uncertain.
    fn rollback(&self, held: &Locked, operation: Operation, quiet: bool) -> Result<bool> {
        if operation.added.is_empty() {
            return Ok(true);
        }
        let mut ledger = self.slot(held, "acquired.json")?;
        let mut ids = acquired(&ledger)?;
        let failed = self.release_checked(operation.added.clone(), quiet, &|| {
            ledger.valid()?;
            self.current().map_err(|_| STATE)
        });
        self.current()?;
        ids.retain(|id| {
            operation.prior.contains(id) || !operation.added.contains(id) || failed.contains(id)
        });
        if ids.is_empty() {
            ledger.clear()?;
        } else {
            ledger.json(&ids)?;
        }
        Ok(failed.is_empty())
    }
    fn release_all(&self, ids: Vec<Id>, quiet: bool) -> Vec<Id> {
        self.release_checked(ids, quiet, &|| Ok(()))
    }
    fn release_checked(
        &self,
        ids: Vec<Id>,
        quiet: bool,
        check: &dyn Fn() -> super::Result<()>,
    ) -> Vec<Id> {
        ids.into_iter()
            .rev()
            .filter(|id| match id.release(&self.home, &self.holder, check) {
                Ok(message) => {
                    if !quiet {
                        eprintln!("Shared helper \"{}\"{message}", id.name);
                    }
                    false
                }
                Err(error) => {
                    if !quiet {
                        let (code, reason) = error.reason();
                        eprintln!(
                            "Shared helper \"{}\" was not released ({code}): {reason}",
                            id.name
                        );
                    }
                    true
                }
            })
            .collect()
    }
}
