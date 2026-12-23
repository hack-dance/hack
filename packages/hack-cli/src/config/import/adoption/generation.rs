//! Publish and restore retained Docker projects. The prepared generation
//! and every intermediate switch are readable by the existing recovery
//! command. An interrupted write can never dispatch to a second writer.
use super::*;
use crate::{
    inputs::absent,
    saved::{Directory, Lease, Record},
};
use std::{
    ffi::{CStr, CString},
    path::PathBuf,
};
mod artifacts;
mod command;
pub(crate) use command::service;
mod canonical;
mod journal;
pub(crate) use journal::{Presence, presence};
mod operation;
mod transfer;
mod wire;
use artifacts::{Original, Saved};
use journal::{Store, state_root};
use wire::{Anchor, Artifact, Checkout, Id, Phase, Publication, Receipt};

const LIMIT: usize = 1024 * 1024;
const STATE: usize = 64 * 1024;
const INVALID: &str =
    "Legacy adoption generation state is invalid, unsafe or changed; values omitted.";
const CHANGED: &str =
    "Legacy adoption source or original resource binding changed; values omitted.";
const BUSY: &str = "Legacy adoption generation is busy or requires explicit interrupted-lock recovery; values omitted.";
const UNSUPPORTED: &str =
    "Legacy adoption conversion is unsupported or compiler admission refused; values omitted.";
type Answer<T> = Result<T, &'static str>;
fn version(plan: &Plan) -> u8 {
    if plan.custom() { 6 } else { 1 }
}

fn stopped(saved: &Saved, store: &Store, plan: &Plan, rollback: Option<bool>) -> Answer<()> {
    let proof = saved.observe(store, plan).ok_or(CHANGED)?;
    let states = runtime::states(&proof, store.signal).ok_or(INVALID)?;
    let mut running = false;
    for s in states.values() {
        if s.paused
            || s.running != (s.status == "running")
            || !matches!(s.status.as_str(), "running" | "created" | "exited")
        {
            return Err(UNSUPPORTED);
        }
        running |= s.running;
    }
    if running {
        return Err(match rollback {
            Some(true) => {
                "The converted project is still running and its file has changed. To keep your edits, stop only this project's original containers in Docker without removing them. Then retry 'hack config adopt --rollback' for the same project and branch."
            }
            Some(false) => {
                "The converted project is still running. Run 'hack down' on the Compose backend for the same project and branch. If an override changed or the command refuses, stop only this project's original containers in Docker without removing them. Then retry 'hack config adopt --rollback' for the same project and branch."
            }
            None => UNSUPPORTED,
        });
    }
    store.check().ok_or(CHANGED)
}

fn prepare(store: &mut Store, plan: &Plan, source: &Original, bytes: &[u8]) -> Answer<Saved> {
    if store
        .current
        .publication
        .as_ref()
        .is_some_and(|p| p.phase != Phase::RolledBack)
    {
        return Err(BUSY);
    }
    let binding = proof::observe(plan, store.signal).ok_or(INVALID)?;
    let verify = || {
        store.check()?;
        source.check()?;
        if proof::observe(plan, store.signal)? != binding {
            return None;
        }
        source.check()?;
        store.check()
    };
    verify().ok_or(INVALID)?;
    verify().ok_or(INVALID)?;
    if !compiled(&plan.candidate) {
        return Err(UNSUPPORTED);
    }
    verify().ok_or(INVALID)?;
    let anchor = Saved::create(store, plan, source, bytes, &binding).ok_or(INVALID)?;
    verify().ok_or(CHANGED)?;
    let saved = Saved::load(store, &anchor).ok_or(INVALID)?;
    saved.plan().ok_or(INVALID)?;
    saved.observe(store, plan).ok_or(CHANGED)?;
    let mut next = store.current.clone();
    next.prepared = Some(anchor);
    next.publication = None;
    next.adoption_receipt_version = version(plan);
    store
        .save(next, || {
            source.check()?;
            saved.check()
        })
        .ok_or(CHANGED)?;
    Ok(saved)
}

fn publish(store: &mut Store, plan: &Plan, saved: &Saved, begin: bool) -> Answer<()> {
    if !compiled(&plan.candidate) {
        return Err(UNSUPPORTED);
    }
    if begin {
        stopped(saved, store, plan, None)?;
        let mut next = store.current.clone();
        next.publication = Some(Publication {
            generation: next.prepared.clone().ok_or(INVALID)?,
            phase: Phase::Switching,
            native: None,
            edited: None,
        });
        let path = plan.root.join(".hack/hack.project.json");
        store
            .save(next, || {
                absent(&path).then_some(())?;
                saved.originals(false, true)
            })
            .ok_or(CHANGED)?;
    }
    stopped(saved, store, plan, None)?;
    saved.move_pair(store, false).ok_or(CHANGED)?;
    saved.install(store).ok_or(CHANGED)?;
    stopped(saved, store, plan, None)?;
    let mut next = store.current.clone();
    let publication = next.publication.as_mut().ok_or(INVALID)?;
    publication.phase = Phase::Active;
    let native = publication.native.clone().ok_or(INVALID)?;
    store
        .save(next, || {
            saved.originals(true, false)?;
            saved.installed(&native)
        })
        .ok_or(CHANGED)
}

fn restore(store: &mut Store, recover: bool, rollback: bool) -> Answer<Option<PathBuf>> {
    let p = store.current.publication.clone().ok_or(INVALID)?;
    if store.current.prepared.as_ref() != Some(&p.generation) {
        return Err(INVALID);
    }
    let saved = Saved::load(store, &p.generation).ok_or(INVALID)?;
    if store.current.adoption_receipt_version != saved.meta.adoption_generation_version
        || p.native
            .as_ref()
            .is_some_and(|native| !native.same_content(&saved.meta.files.candidate))
    {
        return Err(INVALID);
    }
    let plan = saved.plan().ok_or(UNSUPPORTED)?;
    match (recover, rollback, p.phase) {
        (true, false, Phase::Switching) if p.edited.is_none() => {
            publish(store, &plan, &saved, false)?;
            return Ok(None);
        }
        (true, true, Phase::Switching | Phase::RollingBack) => {}
        (false, true, Phase::Active) if p.native.is_some() && p.edited.is_none() => {
            let (current, edited) = saved.classify().ok_or(CHANGED)?;
            stopped(&saved, store, &plan, Some(edited))?;
            let mut next = store.current.clone();
            let public = next.publication.as_mut().ok_or(INVALID)?;
            if !edited {
                public.native = Some(current.clone());
            }
            public.phase = Phase::RollingBack;
            store
                .save(next, || {
                    saved.originals(true, false)?;
                    (saved.classify()? == (current, edited)).then_some(())
                })
                .ok_or(CHANGED)?;
        }
        _ => return Err(INVALID),
    }
    if p.phase == Phase::Switching {
        let mut next = store.current.clone();
        next.publication.as_mut().ok_or(INVALID)?.phase = Phase::RollingBack;
        store.save(next, || saved.check()).ok_or(CHANGED)?;
    }
    stopped(&saved, store, &plan, None)?;
    saved.archive(store).ok_or(CHANGED)?;
    saved.move_pair(store, true).ok_or(CHANGED)?;
    stopped(&saved, store, &plan, None)?;
    let mut next = store.current.clone();
    let publication = next.publication.as_mut().ok_or(INVALID)?;
    publication.phase = Phase::RolledBack;
    let archive = publication.edited.as_ref().map(|_| saved.archived_path());
    let publication = publication.clone();
    store
        .save(next, || {
            saved.originals(false, false)?;
            saved.archived(&publication)
        })
        .ok_or(CHANGED)?;
    Ok(archive)
}

struct Request {
    prior: Option<Record>,
    source: Option<(Plan, Original, Vec<u8>)>,
    recover: bool,
    rollback: bool,
    stop: Option<std::time::Duration>,
}
enum Outcome {
    Published(Option<PathBuf>),
    Exit(u8),
}

impl Request {
    fn select(cmd: &Invocation, root: &Path) -> Option<Self> {
        let recover = cmd.flag("recover");
        let rollback = cmd.flag("rollback");
        let stop = if cmd.flag("stop") {
            Some(operation::timeout()?)
        } else {
            None
        };
        let state = state_root(root);
        let mut busy = false;
        let prior = if !absent(&state) {
            if !absent(&state.join("mutation.lock")) || !absent(&state.join("recovery.lock")) {
                return None;
            }
            layout::no_overrides(root, true)?;
            Directory::hold(&state, true)?;
            let record = Record::read(&state.join("receipt.json"), STATE)?;
            let rec = serde_json::from_slice::<Receipt>(record.contents()).ok()?;
            if !matches!(rec.adoption_receipt_version, 1 | 6) || rec.kind != wire::KIND {
                return None;
            }
            if let Some(anchor) = rec.prepared.as_ref() {
                if let Some(saved) = Saved::read(root, anchor) {
                    saved.plan()?;
                } else if !(rollback || recover) {
                    return None;
                }
            }
            busy = rec
                .publication
                .as_ref()
                .is_some_and(|p| p.phase != Phase::RolledBack)
                || rec.pending.is_some();
            Some(record)
        } else {
            None
        };
        let source = if recover || rollback || busy {
            prior.as_ref()?;
            None
        } else if prior.is_some() {
            let (plan, source) = Original::existing(root)?;
            let bytes = canonical::candidate(&plan)?;
            Some((plan, source, bytes))
        } else {
            let selected = Selection::select(root).ok()??;
            let candidate = canonical::candidate(&selected.plan)?;
            let source = Original::pin(&selected)?;
            Some((selected.plan, source, candidate))
        };
        Some(Self {
            prior,
            source,
            recover,
            rollback,
            stop,
        })
    }
    fn execute(self, store: &mut Store) -> Answer<Outcome> {
        if let Some(before) = self.prior {
            before.unchanged().ok_or(CHANGED)?;
        } else if store.current.prepared.is_some() || store.current.publication.is_some() {
            return Err(CHANGED);
        }
        if store.current.pending.is_some() && !(self.recover && self.stop.is_some()) {
            return Err(BUSY);
        }
        if self.source.is_none() && !(self.recover || self.rollback) {
            return Err(BUSY);
        }
        let (plan, saved) = if let Some((plan, source, bytes)) = self.source {
            let saved = prepare(store, &plan, &source, &bytes)?;
            source.check().ok_or(CHANGED)?;
            (plan, saved)
        } else if self.recover && self.stop.is_some() {
            let anchor = store.current.prepared.as_ref().ok_or(INVALID)?;
            let saved = Saved::load(store, anchor).ok_or(INVALID)?;
            if saved.meta.adoption_generation_version != store.current.adoption_receipt_version {
                return Err(INVALID);
            }
            let plan = saved.plan().ok_or(UNSUPPORTED)?;
            saved.observe(store, &plan).ok_or(CHANGED)?;
            (plan, saved)
        } else {
            return restore(store, self.recover, self.rollback).map(Outcome::Published);
        };
        if let Some(limit) = self.stop {
            let code = operation::stop(store, &saved, &plan, limit, self.recover)?;
            if code != 0 {
                return Ok(Outcome::Exit(code));
            }
        }
        publish(store, &plan, &saved, true)?;
        Ok(Outcome::Published(None))
    }
    fn perform(self, root: &Path, signal: &AtomicUsize) -> Answer<Outcome> {
        let mut store = Store::open(
            root,
            journal::Access::Adopt {
                create: self.prior.is_none(),
            },
            signal,
        )
        .ok_or_else(|| {
            if absent(&state_root(root).join("mutation.lock")) {
                INVALID
            } else {
                BUSY
            }
        })?;
        let result = self.execute(&mut store);
        store.lease.release().ok_or(INVALID)?;
        result
    }
}

fn success(machine: bool, rollback: bool, archive: Option<PathBuf>) -> io::Result<ExitCode> {
    let status = if rollback { "rolled-back" } else { "active" };
    let mut stdout = io::stdout().lock();
    if machine {
        #[derive(Serialize)]
        struct Report<'a> {
            adoption_version: u8,
            owner: &'a str,
            status: &'a str,
            original_data: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            edited_candidate_archive: Option<PathBuf>,
        }
        serde_json::to_writer(
            &mut stdout,
            &Report {
                adoption_version: 1,
                owner: "legacy-compose",
                status,
                original_data: "retained",
                edited_candidate_archive: archive,
            },
        )?;
        writeln!(stdout)?;
    } else {
        writeln!(
            stdout,
            "Legacy adoption {status}; original resource identities and data retained."
        )?;
        if let Some(path) = archive {
            writeln!(
                stdout,
                "Your edited .hack/hack.project.json was kept at {}",
                path.display()
            )?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub(super) fn run(cmd: &Invocation, root: &Path) -> Option<io::Result<ExitCode>> {
    if std::env::var_os("HACK_CONFIG_COMPILER_BINARY").is_some() {
        return None;
    }
    if absent(&state_root(root)) && matches!(legacy::discover(root), Some(legacy::Family::Absent)) {
        return Some(output::failure(
            cmd.flag("json"),
            "E_CONFIG_INVALID",
            INVALID,
        ));
    }
    if cmd.value("branch").is_some() {
        return None;
    }
    let rollback = cmd.flag("rollback");
    let signals = QuitSignals::listen().ok()?;
    let result = Request::select(cmd, root)?.perform(root, &signals.status);
    if let Some(exit) = crate::process::interrupted_exit(&signals.status) {
        return Some(Ok(exit));
    }
    Some(match result {
        Ok(Outcome::Exit(code)) => Ok(ExitCode::from(code)),
        Ok(Outcome::Published(archive)) => success(cmd.flag("json"), rollback, archive),
        Err(message) => output::failure(cmd.flag("json"), "E_CONFIG_INVALID", message),
    })
}
