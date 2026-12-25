//! Only a negative, read-only eligibility reply can select a pool. Once
//! reserved, the owner survives every boot and an interrupted operation
//! remains addressable through its exact checkout and runtime home.
use super::{Client, Details, Phase, Run, Store, status::Status, submit::Start};
use crate::{
    process::uuid,
    saved::direct::{Binding, Lifetime, Operation},
};

pub(super) enum Admission {
    Pool,
    Resume(Run),
    Fresh(Run),
}

fn id() -> Option<String> {
    Some(uuid().ok()?.replace('-', ""))
}

fn idle(run: &Run) -> Run {
    Run {
        direct: Binding {
            phase: Phase::Idle,
            boot: None,
        },
        ..run.clone()
    }
}

pub(super) fn withdraw(store: &mut Store, lock: &Operation, run: &Run) -> Option<()> {
    if store.run() != Some(run) || run.direct.phase != Phase::Starting {
        return None;
    }
    store.publish(lock, idle(run))
}

impl Start<'_> {
    pub fn proposal(&self, store: &Store, detached: bool) -> Option<Run> {
        self.current(store)?;
        let review = self.review;
        Some(Run {
            run: id()?,
            owner: match store.run() {
                Some(known) => known.owner.clone(),
                None => id()?,
            },
            namespace: review.namespace.clone(),
            plan_id: review.id.clone(),
            direct: Binding {
                phase: Phase::Reserving,
                boot: None,
            },
            #[cfg(direct_authored)]
            host_processes: match &review.input.source {
                super::input::Source::Authored(snapshot) if snapshot.has_processes() => {
                    Some(crate::saved::direct::HostProcesses::Pending)
                }
                _ => None,
            },
            #[cfg(not(direct_authored))]
            host_processes: None,
            aws: (),
            profiles: review.profiles.clone(),
            effective_env_name: review.input.name.clone(),
            runtime_metadata: self.launch.options.metadata,
            unmanaged_environment: review.input.unmanaged,
            base_only_environment: review.input.base_only,
            detached,
        })
    }

    #[cfg(test)]
    pub fn bind(&self, store: &mut Store, detached: bool) -> Option<Admission> {
        self.bind_after(store, detached, || Some(false))
    }

    pub fn bind_after(
        &self,
        store: &mut Store,
        detached: bool,
        publish_intent: impl FnOnce() -> Option<bool>,
    ) -> Option<Admission> {
        if self
            .review
            .input
            .compose()
            .is_some_and(|s| !s.local.ready())
        {
            return None;
        }
        let mut next = self.proposal(store, detached)?;
        if store.run().is_none() && !self.eligible(store, &next)? {
            return Some(Admission::Pool);
        }
        #[cfg(direct_authored)]
        if let Some(run) = store.run()
            && run.direct.phase == Phase::Running
            && let super::input::Source::Authored(snapshot) = &self.review.input.source
        {
            snapshot.confirm_processes(self.client, run, &self.review.id)?;
        }
        // The registry can be touched only once the request is ours.
        // Revalidate before writing any reservation or resuming a VM.
        let saved = publish_intent()?;
        if saved || store.run().is_none() {
            self.current(store)?;
        }
        if store.run().is_none() {
            store.publish(self.lock, next.clone())?;
        }
        let retained = store.run()?.clone();
        match retained.direct.phase {
            Phase::Running => return Some(Admission::Resume(retained)),
            Phase::Starting => {
                store.interrupted();
                return None;
            }
            Phase::Reserving => {
                self.enroll(store, &retained)?;
                store.publish(self.lock, idle(&retained))?;
            }
            Phase::Idle => {}
        }
        self.current(store)?;
        crate::saved::direct::hooks::Journal::admit(store, self.lock)?;
        next.direct.phase = Phase::Starting;
        next.run = id()?;
        store.publish(self.lock, next.clone())?;
        Some(Admission::Fresh(next))
    }

    /// Starting stays provisional until every selected process is live.
    /// A prepared owner and a VM request both require this second write.
    #[cfg(direct_authored)]
    pub fn start_processes(
        &self,
        store: &mut Store,
        run: &Run,
        hooks: &crate::compose::NativeHooks,
    ) -> Option<Run> {
        if run.direct.phase != Phase::Starting || store.run() != Some(run) {
            return None;
        }
        let receipt = hooks.start_processes(run, self.client.signal, || self.current(store))?;
        let mut ready = run.clone();
        ready.host_processes = Some(crate::saved::direct::HostProcesses::Ready { receipt });
        store.publish(self.lock, ready.clone())?;
        Some(ready)
    }

    pub fn boot(&self, store: &mut Store, run: &Run, owner: &Lifetime) -> Option<(Run, Status)> {
        owner.check()?;
        let result = self.start(store, run, false)?;
        owner.check()?;
        let mut live = run.clone();
        live.direct = Binding {
            phase: Phase::Running,
            boot: Some(result.boot.clone()?),
        };
        store.publish(self.lock, live.clone())?;
        Some((live, result))
    }
}

/// Verify the same empty checkout and runtime home on both sides of a
/// read-only operation. A missing JSON file cannot rule out a pending launch.
pub(super) fn vacant<T>(
    client: &Client<'_>,
    store: Option<&Store>,
    inspect: impl FnOnce(&'static str) -> Option<T>,
) -> Option<T> {
    let home = if store.is_none() && !crate::inputs::absent(client.home) {
        Some(crate::saved::Directory::hold(client.home, true)?)
    } else {
        None
    };
    let state = || {
        (client.validate)()?;
        client.pin.check(client.binary)?;
        if let Some(store) = store {
            store.vacant()?;
        } else {
            super::prepare::first(client.project)?;
            let Some(held) = &home else {
                return crate::inputs::absent(client.home).then_some("runtime_not_set_up");
            };
            held.check()?;
        }
        Some("not_started")
    };
    let before = state()?;
    let result = inspect(before)?;
    (before == state()?).then_some(result)
}

pub(super) struct Stopped {
    pub run: Option<String>,
    pub graceful: Option<bool>,
}

pub(super) fn stop_guest(
    client: &Client<'_>,
    store: &Store,
    lock: &Operation,
    run: &Run,
    owner: Option<&Lifetime>,
) -> Option<Stopped> {
    if !matches!(run.direct.phase, Phase::Starting | Phase::Running) || store.run() != Some(run) {
        return None;
    }
    lock.check()?;
    // The outer helper can exit while hack-vmm still owns the provisional
    // boot. A status taken before rollback and a down after it would describe
    // different stacks. Wait once, then sample and stop the same run.
    if run.direct.phase == Phase::Starting {
        client.check(store)?;
        hack_runtime_core::provider::direct_vmm::wait_for_launch(
            &client.candidate()?,
            &run.owner,
            std::time::Duration::from_secs(45),
            || crate::process::interrupted_exit(client.signal).is_some(),
        )
        .ok()?;
        lock.check()?;
        if let Some(token) = owner {
            token.check()?;
        }
    }
    client.status(store, run)?;
    let result: Status =
        client.request_checked(store, run, "down", Details::default(), Some(lock), || {
            if let Some(owner) = owner {
                owner.check()?;
            }
            lock.check()
        })?;
    result.check(run)?;
    if result.phase != "idle" {
        return None;
    }
    Some(Stopped {
        run: Some(run.run.clone()),
        graceful: result.graceful,
    })
}

pub(super) fn publish_idle(store: &mut Store, lock: &Operation, run: &Run) -> Option<()> {
    if store.run() != Some(run) {
        return None;
    }
    store.publish(lock, idle(run))?;
    let _ = super::environment::forget(store, lock, run);
    Some(())
}

/// Host processes belong to the launch record. Even if the user has
/// interrupted a start, retire only the unchanged controller entry while
/// the project operation and runtime ownership are still held.
pub(super) fn retire_processes(
    client: &Client<'_>,
    store: &Store,
    lock: &Operation,
    hooks: &crate::compose::NativeHooks,
) -> Option<()> {
    hooks.retire_processes(&std::sync::atomic::AtomicUsize::new(0), || {
        client.pin.check(client.binary)?;
        (client.authority)()?;
        lock.check()?;
        store.check()
    })
}

pub(super) fn down(
    client: &Client<'_>,
    store: &mut Store,
    hooks: &crate::compose::NativeHooks,
) -> Option<Result<Stopped, crate::compose::HookFailure>> {
    let mut lock = store.acquire_for(client.signal)?;
    if !hooks.is_empty() {
        lock.uncover()?;
    }
    let run = store.run()?.clone();
    client.check(store)?;
    let token = match run.direct.phase {
        Phase::Reserving => {
            store.interrupted();
            return None;
        }
        Phase::Idle => {
            if run.host_processes.is_some()
                && retire_processes(client, store, &lock, hooks).is_none()
            {
                return Some(Err(crate::compose::HookFailure::Process));
            }
            if let Err(failure) = hooks.retry_helpers(&run, || {
                client.check(store)?;
                lock.check()?;
                Lifetime::capture(store, &run)?
                    .acknowledged()?
                    .then_some(())
            }) {
                return Some(Err(failure));
            }
            client.check(store)?;
            lock.release()?;
            return Some(Ok(Stopped {
                run: None,
                graceful: None,
            }));
        }
        Phase::Starting => None,
        Phase::Running => Some(Lifetime::capture(store, &run)?),
    };
    use crate::saved::direct::hooks::{Caller, Journal};
    let mut journal = Journal::load(store)?;
    let caller = Caller::Command(hooks.has_stop());
    if let Some(owner) = &token {
        if hooks.has_owner_work() {
            client.status(store, &run)?;
        }
        let before = journal.before(store, &lock, caller, |current| {
            hooks.down(false, client.signal, || {
                client.check(store)?;
                owner.check()?;
                current()
            })
        })?;
        if let Err(failure) = before {
            return Some(Err(failure));
        }
    }
    client.check(store)?;
    lock.check()?;
    if let Some(owner) = &token {
        owner.check()?;
    }
    if hooks.mark_stopping(client.signal, &run).is_none() {
        return Some(Err(crate::compose::HookFailure::Helper));
    }
    let stopped = stop_guest(client, store, &lock, &run, token.as_ref())?;
    // A running frontend observes idle before it can acknowledge shutdown.
    // An interrupted launch may have no frontend to acknowledge anything.
    // Keep its exact Starting record until the host resources are retired.
    if token.is_some() {
        publish_idle(store, &lock, &run)?;
    }
    // The TypeScript owner also retires its own processes on external
    // shutdown. If it won the controller lock, require its acknowledgement
    // and a positive journal read. Never try to stop a replacement entry.
    let retired = retire_processes(client, store, &lock, hooks).is_some();
    if let Some(wait) = &token {
        wait.wait(client.signal)?;
    }
    if !retired {
        client.check(store)?;
        lock.check()?;
        if token.is_none() || hooks.released_by_owner().is_none() {
            return Some(Err(crate::compose::HookFailure::Process));
        }
    }
    client.check(store)?;
    lock.check()?;
    if hooks
        .release_helpers(|| {
            client.check(store)?;
            lock.check()
        })
        .is_none()
    {
        return Some(Err(crate::compose::HookFailure::Helper));
    }
    if token.is_some() {
        let after = journal.after(store, &lock, caller, |current| {
            hooks.down(true, client.signal, || {
                client.check(store)?;
                current()
            })
        })?;
        if let Err(failure) = after {
            return Some(Err(failure));
        }
    } else {
        client.check(store)?;
        publish_idle(store, &lock, &run)?;
    }
    client.check(store)?;
    lock.release()?;
    Some(Ok(stopped))
}
