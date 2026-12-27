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

#[derive(serde::Deserialize)]
struct DownReply {
    #[serde(flatten)]
    status: Status,
    #[serde(default, rename = "killTimeouts")]
    kill_timeouts: serde_json::Value,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct KillTimeout {
    pub service: String,
    pub wait_ms: u64,
}

#[derive(Default)]
pub(super) struct Stopped {
    pub run: Option<String>,
    pub graceful: Option<bool>,
    pub kill_timeouts: Vec<KillTimeout>,
}

impl DownReply {
    // Both inventories have already passed Status::check. Keep runtime order,
    // but discard every observation for a repeated service, even if one of
    // its waits is malformed. Only names from the bounded plan enter the map.
    fn waits(&self, before: &Status) -> Vec<KillTimeout> {
        let mut waits = indexmap::IndexMap::new();
        for row in self.kill_timeouts.as_array().into_iter().flatten() {
            let Some(service) = row["service"].as_str() else {
                continue;
            };
            if !self.status.stoppable_service(service) || !before.stoppable_service(service) {
                continue;
            }
            let wait = row["waitMs"]
                .as_u64()
                .filter(|ms| (1..=super::DOWN_TIMEOUT_MS).contains(ms));
            waits
                .entry(service)
                .and_modify(|ms| *ms = None)
                .or_insert(wait);
        }
        waits
            .into_iter()
            .filter_map(|(service, wait)| {
                wait.map(|wait_ms| KillTimeout {
                    service: service.to_owned(),
                    wait_ms,
                })
            })
            .collect()
    }

    fn confirmed(&self, run: &Run, before: &Status) -> Option<Stopped> {
        self.status.check(run)?;
        if self.status.phase != "idle" {
            return None;
        }
        // Advisory details from this down only. Older runtimes omit them,
        // and malformed timing data cannot invalidate a confirmed stop.
        Some(Stopped {
            run: Some(run.run.clone()),
            graceful: self.status.graceful,
            kill_timeouts: self.waits(before),
        })
    }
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
    let before = client.status(store, run)?;
    let result: DownReply =
        client.request_checked(store, run, "down", Details::default(), Some(lock), || {
            if let Some(owner) = owner {
                owner.check()?;
            }
            lock.check()
        })?;
    result.confirmed(run, &before)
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
            return Some(Ok(Stopped::default()));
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

#[test]
fn only_confirmed_stops_report_ordered_positive_service_waits() {
    use crate::saved::direct::tests::{fixture, sample};
    use serde_json::{Value, json};
    let (_root, project, home) = fixture();
    let run = sample(&Store::open(&project, &home, None, true).unwrap());
    let mut response = json!({"phase":"idle","boot":null,"plan":null,"running":false,"ready":false,
        "services":["web","api","migrate","after"],"completed":["migrate"],
        "containers":[],"forwards":[],"routes":[]});
    let before: Status = serde_json::from_value(json!({
        "phase":"running","boot":"30000000-0000-4000-8000-000000000001","plan":run.plan_id,
        "running":true,"ready":false,"services":["web","api","migrate","before"],
        "completed":["migrate"],"containers":[],"forwards":[],"routes":[]
    }))
    .unwrap();
    before.check(&run).unwrap();
    let confirm = |value: &Value| {
        serde_json::from_value::<DownReply>(value.clone())
            .unwrap()
            .confirmed(&run, &before)
    };
    for invalid in [
        json!([]),
        json!([{"service":"web","waitMs":0}]),
        json!([{"service":"bad\nname","waitMs":1}]),
        json!([{"service":"web","waitMs":"1000"}]),
        json!([{"service":"web","waitMs":45_001}]),
        json!([{"service":"web","waitMs":1},{"service":"web","waitMs":2}]),
        json!([{"service":"migrate","waitMs":100}]),
        json!([{"service":"unknown","waitMs":100}]),
        json!([{"service":"before","waitMs":1},{"service":"after","waitMs":1}]),
    ] {
        response["killTimeouts"] = invalid;
        let stopped = confirm(&response).unwrap();
        assert!(!stopped.summary(true, 0.0).contains("killTimeouts"));
        assert!(!stopped.summary(false, 0.0).contains("kill timeout"));
    }
    let waits = json!([{"service":"web","waitMs":250},{"service":"api","waitMs":2000}]);
    response["killTimeouts"] = waits.clone();
    let stopped = confirm(&response).unwrap();
    let output: Value = serde_json::from_str(&stopped.summary(true, 1.0)).unwrap();
    assert_eq!(output["killTimeouts"], waits);
    let text = stopped.summary(false, 1.0);
    assert_eq!(text.lines().count(), 3);
    assert!(text.contains("\n! kill timeout  web (0.3s), api (2.0s) did not exit on its stop signal\nHandle SIGTERM / stop_signal"));
    assert_eq!(text.matches("Handle SIGTERM").count(), 1);

    // Drop the ambiguous service without losing unrelated valid evidence.
    response["killTimeouts"] = json!([
        {"service":"web","waitMs":1},{"service":"web","waitMs":"bad"},
        {"service":"api","waitMs":45_000},{"service":"migrate","waitMs":1}
    ]);
    let stopped = confirm(&response).unwrap();
    let output: Value = serde_json::from_str(&stopped.summary(true, 45.0)).unwrap();
    assert_eq!(
        output["killTimeouts"],
        json!([{"service":"api","waitMs":45_000}])
    );
    response["killTimeouts"] = json!([{"service":"web","waitMs":1}]);
    let stopped = confirm(&response).unwrap();
    let output: Value = serde_json::from_str(&stopped.summary(true, 1.0)).unwrap();
    assert_eq!(output["killTimeouts"], response["killTimeouts"]);
    let mut empty = response.clone();
    empty["services"] = json!([]);
    empty["completed"] = json!([]);
    assert!(confirm(&empty).unwrap().kill_timeouts.is_empty());
    response["phase"] = json!("stopping");
    assert!(confirm(&response).is_none());
    response["phase"] = json!("idle");
    response["running"] = json!(true);
    assert!(confirm(&response).is_none());
}
