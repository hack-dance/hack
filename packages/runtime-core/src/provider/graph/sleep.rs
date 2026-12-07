//! Crash-recoverable project sleep (`cgroup` freeze) and wake (`cgroup` thaw).
//!
//! Three closed receipt phases bridge `ready-observed` and `sleeping`:
//! - `sleep-intent`: committed durably (alongside `sleep_pending` container IDs)
//!   before any `POST /containers/{id}/pause` effect; re-running `sleep`, `wake`,
//!   or `cleanup` settles any in-flight pause before inspecting and transitioning.
//! - `sleeping`: committed only after every `POST /pause` settled and
//!   independent re-inspection proves every live owned container reports
//!   `State.Paused == true`.
//! - `wake-intent`: committed durably before any `POST /containers/{id}/unpause`
//!   effect; re-running `wake` or `cleanup` recovers deterministically without
//!   ever sending SIGTERM or `docker exec` to a frozen cgroup.
//!
//! `HostRelayRuntime::cleanup` and `graph::cleanup` enforce the thaw gate via
//! [`thaw_for_cleanup`] before stopping relay listeners, writing
//! `cleanup-intent`, or invoking [`super::shutdown::stop_owned`].
use super::*;
use crate::provider::engine::pause::PauseOutcome;
use std::time::Instant;

pub(super) const SLEEP_INTENT: &str = "sleep-intent";
pub(super) const SLEEPING: &str = "sleeping";
pub(super) const WAKE_INTENT: &str = "wake-intent";

#[cfg(all(test, target_os = "macos"))]
std::thread_local! {
    static SLEEP_FAULT_POINT: std::cell::RefCell<Option<&'static str>> = const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, target_os = "macos"))]
pub(super) fn with_sleep_fault<T>(point: &'static str, f: impl FnOnce() -> T) -> T {
    struct Guard(Option<&'static str>);
    impl Drop for Guard {
        fn drop(&mut self) {
            SLEEP_FAULT_POINT.with(|slot| *slot.borrow_mut() = self.0);
        }
    }
    let previous = SLEEP_FAULT_POINT.with(|slot| slot.borrow_mut().replace(point));
    let _guard = Guard(previous);
    f()
}

#[cfg(all(test, target_os = "macos"))]
fn maybe_fault(point: &str) -> Result<(), CandidateError> {
    let triggered = SLEEP_FAULT_POINT.with(|slot| slot.borrow().as_deref() == Some(point));
    if triggered {
        return Err(error(
            "graph_fault_injected",
            format!("Injected sleep/wake fault at '{point}'."),
        ));
    }
    Ok(())
}

/// Whether a graph receipt phase belongs to the sleep/wake state machine.
pub(super) fn is_sleep_phase(phase: &str) -> bool {
    matches!(phase, SLEEP_INTENT | SLEEPING | WAKE_INTENT)
}

/// Whether cleanup must run [`thaw_for_cleanup`] before stopping relay listeners
/// or containers. Covers every sleep phase, `reconciled-cleanup-only` (which may
/// still hold paused containers even after its last pending entry clears), and
/// any receipt carrying unsettled `sleep_pending` / `wake_pending` entries.
pub(super) fn needs_cleanup_thaw(receipt: &Receipt) -> bool {
    is_sleep_phase(&receipt.phase)
        || receipt.phase == "reconciled-cleanup-only"
        || !receipt.sleep_pending.is_empty()
        || !receipt.wake_pending.is_empty()
}

/// Lock-free check used by the foreground owner's supervisor tick to avoid
/// polling or re-arming probes while a run is in any sleep/wake phase.
/// Authoritative checks still re-load `state.json` under the provider lease.
#[cfg(target_os = "macos")]
pub(super) fn is_run_sleeping(candidate: &Candidate, run: &str) -> bool {
    let Ok(root) = directory(candidate, run) else {
        return false;
    };
    let Ok(value) = state::read::<Value>(&root.join("state.json")) else {
        return false;
    };
    value["phase"].as_str().is_some_and(is_sleep_phase)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContainerPauseState {
    paused: bool,
    running: bool,
    restarting: bool,
}

fn parse_pause_state(
    value: &Value,
    code: &'static str,
) -> Result<ContainerPauseState, CandidateError> {
    let state = &value["State"];
    let paused = state["Paused"].as_bool().ok_or_else(|| {
        error(
            code,
            "Owned container inspection did not report a boolean State.Paused.",
        )
    })?;
    let running = state["Running"].as_bool().ok_or_else(|| {
        error(
            code,
            "Owned container inspection did not report a boolean State.Running.",
        )
    })?;
    let restarting = state["Restarting"].as_bool().unwrap_or(false);
    Ok(ContainerPauseState {
        paused,
        running,
        restarting,
    })
}

fn is_completed_service(receipt: &Receipt, resource: &Resource) -> bool {
    receipt.readiness.get(&resource.key) == Some(&Condition::Completed)
}

fn container_resources(receipt: &Receipt) -> Vec<&Resource> {
    receipt
        .resources
        .values()
        .filter(|resource| resource.kind == Kind::Container)
        .collect()
}

fn require_started_container_id<'a>(
    resource: &'a Resource,
    code: &'static str,
) -> Result<&'a str, CandidateError> {
    if resource.phase != "started" {
        return Err(error(
            code,
            format!(
                "Owned container '{}' is recorded in phase '{}', not 'started'.",
                resource.key, resource.phase
            ),
        ));
    }
    resource.id.as_deref().ok_or_else(|| {
        error(
            code,
            format!(
                "Owned container '{}' has no recorded immutable container ID.",
                resource.key
            ),
        )
    })
}

fn dispatch_pause_chunk(engine: &Engine<'_>, chunk: &[String]) -> Vec<(String, PauseOutcome)> {
    if chunk.len() == 1 || engine.is_fixture_active() {
        return chunk
            .iter()
            .map(|id| (id.clone(), engine.pause_container_settled(id)))
            .collect();
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = chunk
            .iter()
            .map(|id| {
                let id_ref = id.as_str();
                (
                    id.clone(),
                    scope.spawn(move || engine.pause_container_settled(id_ref)),
                )
            })
            .collect();
        handles
            .into_iter()
            .map(|(id, handle)| {
                let outcome = handle.join().unwrap_or_else(|_| {
                    PauseOutcome::Uncertain(error(
                        "engine_protocol",
                        "Container pause worker panicked.",
                    ))
                });
                (id, outcome)
            })
            .collect()
    })
}

fn dispatch_unpause_chunk(engine: &Engine<'_>, chunk: &[String]) -> Vec<(String, PauseOutcome)> {
    if chunk.len() == 1 || engine.is_fixture_active() {
        return chunk
            .iter()
            .map(|id| (id.clone(), engine.unpause_container_settled(id)))
            .collect();
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = chunk
            .iter()
            .map(|id| {
                let id_ref = id.as_str();
                (
                    id.clone(),
                    scope.spawn(move || engine.unpause_container_settled(id_ref)),
                )
            })
            .collect();
        handles
            .into_iter()
            .map(|(id, handle)| {
                let outcome = handle.join().unwrap_or_else(|_| {
                    PauseOutcome::Uncertain(error(
                        "engine_protocol",
                        "Container unpause worker panicked.",
                    ))
                });
                (id, outcome)
            })
            .collect()
    })
}

fn inspect_container_wave<'e>(
    engine: &Engine<'e>,
    receipt: &Receipt,
    resources: &[&Resource],
) -> Result<Vec<Option<Value>>, CandidateError> {
    if resources.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(resources.len());
    for chunk in resources.chunks(execution::MAX_WAVE_CONCURRENCY) {
        if chunk.len() == 1 || engine.is_fixture_active() {
            for resource in chunk {
                out.push(inspect_resource(engine, receipt, resource)?);
            }
            continue;
        }
        let outcomes: Vec<Result<Option<Value>, CandidateError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|resource| scope.spawn(move || inspect_resource(engine, receipt, resource)))
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle.join().unwrap_or_else(|_| {
                        Err(error(
                            "engine_protocol",
                            "Container inspection worker panicked.",
                        ))
                    })
                })
                .collect()
        });
        for outcome in outcomes {
            out.push(outcome?);
        }
    }
    Ok(out)
}

fn condition_str(condition: Condition) -> &'static str {
    match condition {
        Condition::Started => "started",
        Condition::Healthy => "healthy",
        Condition::Completed => "completed",
    }
}

fn validate_awake_observation(
    receipt: &Receipt,
    resource: &Resource,
    obs: Observation,
) -> Result<(), CandidateError> {
    if obs == Observation::Paused {
        return Err(error(
            "graph_wake_uncertain",
            format!(
                "Owned container '{}' still reports State.Paused == true.",
                resource.key
            ),
        ));
    }
    if is_completed_service(receipt, resource) {
        if matches!(
            obs,
            Observation::Running { .. } | Observation::Exited { code: 0 }
        ) {
            return Ok(());
        }
        return Err(error(
            "graph_wake_uncertain",
            format!(
                "Completed service '{}' is in non-ready state ({obs:?}) and cannot be declared ready.",
                resource.key
            ),
        ));
    }
    if matches!(obs, Observation::Running { .. }) {
        return Ok(());
    }
    Err(error(
        "graph_wake_uncertain",
        format!(
            "Owned container '{}' is not running ({obs:?}) and cannot be declared ready.",
            resource.key
        ),
    ))
}

fn wake_service_summary(receipt: &Receipt, resource: &Resource, obs: Observation) -> Value {
    let (state, health, exit_code): (&str, Option<&str>, Option<i64>) = match obs {
        Observation::Running { health } => (
            "running",
            Some(match health {
                Health::None => "none",
                Health::Starting => "starting",
                Health::Healthy => "healthy",
                Health::Unhealthy => "unhealthy",
            }),
            None,
        ),
        Observation::Created => ("created", None, None),
        Observation::Exited { code } => ("exited", None, Some(code)),
        Observation::Dead => ("dead", None, None),
        Observation::Paused => ("paused", None, None),
        Observation::Restarting => ("restarting", None, None),
    };
    let readiness = receipt
        .readiness
        .get(&resource.key)
        .copied()
        .map(condition_str);
    json!({
        "service": resource.key,
        "container": resource.id,
        "state": state,
        "health": health,
        "readiness": readiness,
        "exit_code": exit_code,
    })
}

/// Live foreground owner proof obtained before acquiring the exclusive provider
/// lease, then cross-checked against the receipt's exact generation, boot
/// binding, and published owner liveness under the lease.
#[cfg(target_os = "macos")]
struct OwnerProof {
    generation: String,
    plan: String,
}

#[cfg(not(target_os = "macos"))]
struct OwnerProof;

#[cfg(target_os = "macos")]
fn verify_live_owner_before_lease(
    candidate: &Candidate,
    run: &str,
    refuse_code: &'static str,
) -> Result<Option<OwnerProof>, CandidateError> {
    let Ok(root) = directory(candidate, run) else {
        return Ok(None);
    };
    if state::check_private_directory(&root).is_err() {
        return Ok(None);
    }
    let Ok(pre) = state::read::<Receipt>(&root.join("state.json")) else {
        return Ok(None);
    };
    if pre.relay_startup.is_none() {
        return Ok(None);
    }
    let status = foreground::request(candidate, run, None).map_err(|_| {
        error(
            refuse_code,
            "Foreground owner is not live for this run; route through recovery instead.",
        )
    })?;
    let ok = status["ok"].as_bool() == Some(true)
        && status["run"].as_str() == Some(run)
        && status["foreground_alive"].as_bool() == Some(true)
        && status["runtime_verified"].as_bool() == Some(true);
    if !ok {
        let detail = status["runtime_error"]
            .as_str()
            .or_else(|| status["code"].as_str())
            .unwrap_or("unverified");
        return Err(error(
            refuse_code,
            format!(
                "Foreground owner runtime verification failed ({detail}); route through recovery instead."
            ),
        ));
    }
    let generation = status["generation"]
        .as_str()
        .filter(|value| hex(value, 64))
        .ok_or_else(|| {
            error(
                refuse_code,
                "Foreground owner status did not include a valid graph generation.",
            )
        })?
        .to_owned();
    let plan = status["plan"]
        .as_str()
        .filter(|value| hex(value, 64))
        .ok_or_else(|| {
            error(
                refuse_code,
                "Foreground owner status did not include a valid plan ID.",
            )
        })?
        .to_owned();
    Ok(Some(OwnerProof { generation, plan }))
}

#[cfg(not(target_os = "macos"))]
fn verify_live_owner_before_lease(
    candidate: &Candidate,
    run: &str,
    refuse_code: &'static str,
) -> Result<Option<OwnerProof>, CandidateError> {
    let Ok(root) = directory(candidate, run) else {
        return Ok(None);
    };
    if state::check_private_directory(&root).is_err() {
        return Ok(None);
    }
    let Ok(pre) = state::read::<Receipt>(&root.join("state.json")) else {
        return Ok(None);
    };
    if pre.relay_startup.is_some() {
        return Err(error(
            refuse_code,
            "Foreground-owned sleep/wake requires macOS foreground owner verification.",
        ));
    }
    Ok(None)
}

#[cfg(target_os = "macos")]
fn verify_live_owner_under_lease(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
    proof: Option<&OwnerProof>,
    refuse_code: &'static str,
) -> Result<(), CandidateError> {
    if let Some(startup) = &receipt.relay_startup {
        let proof = proof.ok_or_else(|| {
            error(
                refuse_code,
                "Foreground owner verification is required before mutating a foreground-owned receipt.",
            )
        })?;
        let expected_control_root =
            startup::receipt_control_root(&candidate.state_root, receipt, engine.guest().boot_id())
                .map_err(|_| {
                    error(
                        refuse_code,
                        "Cannot derive current-boot control root for foreground receipt.",
                    )
                })?;
        if startup.control_root != expected_control_root {
            return Err(error(
                refuse_code,
                "Graph receipt belongs to an ended VM boot; route through cross-boot recovery.",
            ));
        }
        let current_generation = foreground::redelivery::generation(receipt)
            .map_err(|_| error(refuse_code, "Cannot compute graph generation for receipt."))?;
        if current_generation != proof.generation || receipt.plan_id != proof.plan {
            return Err(error(
                refuse_code,
                "Graph receipt changed after foreground owner verification.",
            ));
        }
        if foreground::transport::published_owner(candidate, &receipt.run)
            .unwrap_or(foreground::transport::PublishedOwner::Uncertain)
            != foreground::transport::PublishedOwner::Running
        {
            return Err(error(
                refuse_code,
                "Foreground owner is no longer running under the provider lease.",
            ));
        }
        return Ok(());
    }
    if foreground::transport::published_owner(candidate, &receipt.run)
        .unwrap_or(foreground::transport::PublishedOwner::Uncertain)
        != foreground::transport::PublishedOwner::Absent
    {
        return Err(error(
            refuse_code,
            "Published foreground owner exists without relay_startup binding; refusing mutation.",
        ));
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn verify_live_owner_under_lease(
    _candidate: &Candidate,
    _engine: &Engine<'_>,
    receipt: &Receipt,
    _proof: Option<&OwnerProof>,
    refuse_code: &'static str,
) -> Result<(), CandidateError> {
    if receipt.relay_startup.is_some() {
        return Err(error(
            refuse_code,
            "Foreground-owned sleep/wake requires macOS foreground owner verification.",
        ));
    }
    Ok(())
}

fn verify_owner_still_running_before_commit(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
    refuse_code: &'static str,
) -> Result<(), CandidateError> {
    engine.guest().verify()?;
    #[cfg(target_os = "macos")]
    if receipt.relay_startup.is_some()
        && foreground::transport::published_owner(candidate, &receipt.run)
            .unwrap_or(foreground::transport::PublishedOwner::Uncertain)
            != foreground::transport::PublishedOwner::Running
    {
        return Err(error(
            refuse_code,
            "Foreground owner exited before sleep/wake could commit.",
        ));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (candidate, receipt, refuse_code);
    Ok(())
}

/// Settle any `POST /containers/{id}/pause` effects whose HTTP reply was lost
/// or whose sender crashed before recording completion.
///
/// On a cross-boot recovery (`cross_boot == true`), the previous VM boot and
/// its `dockerd` are gone, so no prior-boot pause request can still execute.
/// On the same boot, at most one pause is ever dispatched per container ID
/// while listed in `sleep_pending`; an entry settles only when inspection
/// proves the container is absent, `State.Paused == true`, or stopped
/// (`!Running && !Restarting`). A still-running unpaused container keeps
/// `sleep` and `wake` uncertain so a late pause cannot refreeze the service
/// while keeping the same container IDs alive.
fn settle_pending_pauses(
    engine: &Engine<'_>,
    receipt: &mut Receipt,
    root: &std::path::Path,
    cross_boot: bool,
    uncertain_code: &'static str,
    fence: &impl Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    if receipt.sleep_pending.is_empty() {
        return Ok(());
    }
    fence()?;
    if cross_boot {
        receipt.sleep_pending.clear();
        state::write(&root.join("state.json"), receipt)?;
        return Ok(());
    }
    let settled = inspect_settled_pending(
        engine,
        receipt,
        &receipt.sleep_pending,
        uncertain_code,
        "Recorded pending pause container ID is not present in the receipt.",
        |state| state.paused || (!state.running && !state.restarting),
    )?;
    if !settled.is_empty() {
        for id in settled {
            receipt.sleep_pending.remove(&id);
        }
        fence()?;
        state::write(&root.join("state.json"), receipt)?;
    }
    if !receipt.sleep_pending.is_empty() {
        return Err(error(
            uncertain_code,
            format!(
                "An earlier container pause request for {} container(s) has not yet settled on the engine; keeping sleep-intent uncertain until it settles, cleanup removes the containers, or the VM reboots.",
                receipt.sleep_pending.len()
            ),
        ));
    }
    Ok(())
}

/// Settle any `POST /containers/{id}/unpause` effects whose HTTP reply was lost
/// or whose sender crashed before recording completion.
///
/// Because at most one unpause is ever dispatched per container ID while listed
/// in `wake_pending` (and `sleep` is blocked while `wake_pending` is non-empty),
/// an entry settles on the same boot only when inspection proves the container
/// is absent, `State.Paused == false`, or stopped (`!Running && !Restarting`).
/// While a listed container still reports `State.Paused == true`, neither a
/// retry unpause nor a new sleep may run, preventing a delayed unpause from
/// thawing a subsequent sleep.
fn settle_pending_unpauses(
    engine: &Engine<'_>,
    receipt: &mut Receipt,
    root: &std::path::Path,
    cross_boot: bool,
    uncertain_code: &'static str,
    fence: &impl Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    if receipt.wake_pending.is_empty() {
        return Ok(());
    }
    fence()?;
    if cross_boot {
        receipt.wake_pending.clear();
        state::write(&root.join("state.json"), receipt)?;
        return Ok(());
    }
    let settled = inspect_settled_pending(
        engine,
        receipt,
        &receipt.wake_pending,
        uncertain_code,
        "Recorded pending unpause container ID is not present in the receipt.",
        |state| !state.paused || (!state.running && !state.restarting),
    )?;
    if !settled.is_empty() {
        for id in settled {
            receipt.wake_pending.remove(&id);
        }
        fence()?;
        state::write(&root.join("state.json"), receipt)?;
    }
    if !receipt.wake_pending.is_empty() {
        return Err(error(
            uncertain_code,
            format!(
                "An earlier container unpause request for {} container(s) has not yet settled on the engine; keeping wake-intent uncertain until it settles, cleanup removes the containers, or the VM reboots.",
                receipt.wake_pending.len()
            ),
        ));
    }
    Ok(())
}

fn inspect_settled_pending(
    engine: &Engine<'_>,
    receipt: &Receipt,
    pending: &BTreeSet<String>,
    uncertain_code: &'static str,
    missing_message: &'static str,
    is_settled: impl Fn(ContainerPauseState) -> bool,
) -> Result<Vec<String>, CandidateError> {
    let pending_ids: Vec<String> = pending.iter().cloned().collect();
    let mut resources = Vec::with_capacity(pending_ids.len());
    for id in &pending_ids {
        let resource = receipt
            .resources
            .values()
            .find(|resource| {
                resource.kind == Kind::Container && resource.id.as_deref() == Some(id.as_str())
            })
            .ok_or_else(|| error(uncertain_code, missing_message))?;
        resources.push(resource);
    }
    let observations = inspect_container_wave(engine, receipt, &resources)?;
    let mut settled = Vec::new();
    for (id, maybe_observed) in pending_ids.into_iter().zip(observations) {
        let Some(observed) = maybe_observed else {
            settled.push(id);
            continue;
        };
        let state = parse_pause_state(&observed, uncertain_code)?;
        if is_settled(state) {
            settled.push(id);
        }
    }
    Ok(settled)
}

fn require_mutable_sleep_receipt(
    root: &std::path::Path,
    receipt: &Receipt,
    refuse_code: &'static str,
) -> Result<(), CandidateError> {
    if root.join("state.pending").exists() || root.join("state.pending").is_symlink() {
        return Err(error(
            "graph_journal_uncertain",
            "Pending graph journal is retained; sleep/wake is blocked until journal reconciliation.",
        ));
    }
    if !receipt.extending.is_empty() {
        return Err(error(
            refuse_code,
            "Graph has an active service extension; settle it before sleep or wake.",
        ));
    }
    if receipt.relay_cleanup.is_some() {
        return Err(error(
            refuse_code,
            "Graph already has an enrolled relay cleanup; sleep/wake is refused.",
        ));
    }
    initializer_cache::require_resolved(receipt)?;
    Ok(())
}

/// Freeze every live owned container of `run` behind a durable `sleep-intent`
/// receipt with per-container `sleep_pending` fencing, independently prove
/// `State.Paused == true` for each live container, and commit `sleeping`.
pub fn sleep(candidate: &Candidate, run: &str) -> Result<Value, CandidateError> {
    let started = Instant::now();
    let owner_proof = verify_live_owner_before_lease(candidate, run, "graph_sleep_refused")?;
    let engine = Engine::connect(candidate)?;
    let (mut receipt, root) = load(candidate, &engine, run)?;
    require_mutable_sleep_receipt(&root, &receipt, "graph_sleep_refused")?;
    verify_live_owner_under_lease(
        candidate,
        &engine,
        &receipt,
        owner_proof.as_ref(),
        "graph_sleep_refused",
    )?;
    settle_pending_pauses(
        &engine,
        &mut receipt,
        &root,
        false,
        "graph_sleep_uncertain",
        &|| Ok(()),
    )?;
    settle_pending_unpauses(
        &engine,
        &mut receipt,
        &root,
        false,
        "graph_sleep_uncertain",
        &|| Ok(()),
    )?;

    match receipt.phase.as_str() {
        SLEEPING => {
            let resources = container_resources(&receipt);
            for resource in &resources {
                require_started_container_id(resource, "graph_sleep_uncertain")?;
            }
            let observations = inspect_container_wave(&engine, &receipt, &resources)?;
            let mut paused_count = 0usize;
            for (resource, maybe_observed) in resources.into_iter().zip(observations) {
                let observed = maybe_observed.ok_or_else(|| {
                    error(
                        "graph_sleep_uncertain",
                        format!(
                            "Sleeping graph container '{}' is absent from the engine.",
                            resource.key
                        ),
                    )
                })?;
                let state = parse_pause_state(&observed, "graph_sleep_uncertain")?;
                if state.paused {
                    paused_count += 1;
                } else if is_completed_service(&receipt, resource) && !state.running {
                    // Already-exited completed init container holds no live process to freeze.
                } else {
                    return Err(error(
                        "graph_sleep_uncertain",
                        format!(
                            "Sleeping graph container '{}' is not paused (State.Paused == false).",
                            resource.key
                        ),
                    ));
                }
            }
            return Ok(json!({
                "run": run,
                "phase": SLEEPING,
                "containers_paused": paused_count,
                "already_sleeping": true,
                "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            }));
        }
        "ready-observed" | SLEEP_INTENT => {}
        other => {
            return Err(error(
                "graph_sleep_refused",
                format!(
                    "Graph phase '{other}' cannot enter sleep; expected 'ready-observed', '{SLEEP_INTENT}', or '{SLEEPING}'."
                ),
            ));
        }
    }

    let mut to_pause = Vec::new();
    {
        let resources = container_resources(&receipt);
        let mut ids = Vec::with_capacity(resources.len());
        for resource in &resources {
            ids.push(require_started_container_id(resource, "graph_sleep_uncertain")?.to_owned());
        }
        let observations = inspect_container_wave(&engine, &receipt, &resources)?;
        for ((resource, id), maybe_observed) in resources.into_iter().zip(ids).zip(observations) {
            let observed = maybe_observed.ok_or_else(|| {
                error(
                    "graph_sleep_uncertain",
                    format!("Owned container '{}' is absent before sleep.", resource.key),
                )
            })?;
            let state = parse_pause_state(&observed, "graph_sleep_uncertain")?;
            if state.paused {
                continue;
            }
            if is_completed_service(&receipt, resource) && !state.running {
                continue;
            }
            if !state.running {
                return Err(error(
                    "graph_sleep_uncertain",
                    format!(
                        "Owned container '{}' is not running and cannot be frozen.",
                        resource.key
                    ),
                ));
            }
            to_pause.push(id);
        }
    }

    let mut settled_in_memory = false;
    if to_pause.is_empty() {
        if receipt.phase != SLEEP_INTENT {
            receipt.set_phase(SLEEP_INTENT);
            state::write(&root.join("state.json"), &receipt)?;
        }
    } else {
        for chunk in to_pause.chunks(execution::MAX_WAVE_CONCURRENCY) {
            // Durable intent + sleep_pending fence BEFORE any engine pause effect.
            let mut needs_write = receipt.phase != SLEEP_INTENT;
            if receipt.phase != SLEEP_INTENT {
                receipt.set_phase(SLEEP_INTENT);
            }
            for id in chunk {
                if receipt.sleep_pending.insert(id.clone()) {
                    needs_write = true;
                }
            }
            if needs_write {
                state::write(&root.join("state.json"), &receipt)?;
            }
            #[cfg(all(test, target_os = "macos"))]
            maybe_fault("sleep-after-arm")?;

            let outcomes = dispatch_pause_chunk(&engine, chunk);
            let mut cleared_any = false;
            let mut first_error = None;
            for (id, outcome) in outcomes {
                match outcome {
                    PauseOutcome::SettledOk => {
                        if receipt.sleep_pending.remove(&id) {
                            cleared_any = true;
                            settled_in_memory = true;
                        }
                    }
                    PauseOutcome::SettledRejected(err) | PauseOutcome::PreSendRefused(err) => {
                        if receipt.sleep_pending.remove(&id) {
                            cleared_any = true;
                        }
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                    PauseOutcome::Uncertain(err) => {
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                }
            }
            if let Some(err) = first_error {
                if cleared_any {
                    state::write(&root.join("state.json"), &receipt)?;
                }
                return Err(err);
            }
        }
    }

    // Independent post-effect observation: never claim `sleeping` without proof.
    let mut paused_count = 0usize;
    let verify_result: Result<(), CandidateError> = (|| {
        let resources = container_resources(&receipt);
        let observations = inspect_container_wave(&engine, &receipt, &resources)?;
        for (resource, maybe_observed) in resources.into_iter().zip(observations) {
            let observed = maybe_observed.ok_or_else(|| {
                error(
                    "graph_sleep_uncertain",
                    format!(
                        "Owned container '{}' disappeared during sleep verification.",
                        resource.key
                    ),
                )
            })?;
            let state = parse_pause_state(&observed, "graph_sleep_uncertain")?;
            if state.paused {
                paused_count += 1;
            } else if is_completed_service(&receipt, resource) && !state.running {
                // Exited completed service stays unpaused.
            } else {
                return Err(error(
                    "graph_sleep_uncertain",
                    format!(
                        "Owned container '{}' did not report State.Paused == true after pause.",
                        resource.key
                    ),
                ));
            }
        }
        Ok(())
    })();
    if let Err(err) = verify_result {
        // Every POST /pause in this wave already returned a settled HTTP reply;
        // clear sleep_pending on disk so subsequent wake/cleanup is not stranded.
        if settled_in_memory {
            let _ = state::write(&root.join("state.json"), &receipt);
        }
        return Err(err);
    }

    verify_owner_still_running_before_commit(candidate, &engine, &receipt, "graph_sleep_refused")?;
    receipt.set_phase(SLEEPING);
    state::write(&root.join("state.json"), &receipt)?;
    drop(engine);

    Ok(json!({
        "run": run,
        "phase": SLEEPING,
        "containers_paused": paused_count,
        "already_sleeping": false,
        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }))
}

fn verify_expected_containers(
    receipt: &Receipt,
    expected: Option<&BTreeMap<String, String>>,
) -> Result<(), CandidateError> {
    let Some(expected) = expected else {
        return Ok(());
    };
    if expected.is_empty() {
        return Err(error(
            "graph_wake_containers_changed",
            "Expected container set for wake cannot be empty.",
        ));
    }
    let mut actual = BTreeMap::new();
    for resource in container_resources(receipt) {
        let Some(id) = resource.id.as_deref() else {
            return Err(error(
                "graph_wake_containers_changed",
                format!(
                    "Owned container '{}' does not match the expected container generation.",
                    resource.key
                ),
            ));
        };
        if actual.insert(resource.key.clone(), id.to_owned()).is_some() {
            return Err(error(
                "graph_wake_containers_changed",
                format!(
                    "Owned container set for '{}' is ambiguous; refusing wake.",
                    resource.key
                ),
            ));
        }
    }
    if actual != *expected {
        return Err(error(
            "graph_wake_containers_changed",
            "Owned containers changed before wake; refusing to unpause replacement containers.",
        ));
    }
    Ok(())
}

/// Thaw every paused owned container of `run` behind a durable `wake-intent`
/// receipt with per-container `wake_pending` fencing, verify foreground
/// owner/generation/boot and live running states, and commit `ready-observed`.
pub fn wake(candidate: &Candidate, run: &str) -> Result<Value, CandidateError> {
    wake_with_expected(candidate, run, None)
}

/// Same as [`wake`], optionally verifying under the provider lease that the
/// receipt's owned container set (`service -> container_id`) still matches
/// `expected_containers` before settling pending state, mutating `state.json`,
/// or sending any `POST /unpause`.
pub fn wake_with_expected(
    candidate: &Candidate,
    run: &str,
    expected_containers: Option<&BTreeMap<String, String>>,
) -> Result<Value, CandidateError> {
    let started = Instant::now();
    let owner_proof = verify_live_owner_before_lease(candidate, run, "graph_wake_refused")?;
    let engine = Engine::connect(candidate)?;
    let (mut receipt, root) = load(candidate, &engine, run)?;
    require_mutable_sleep_receipt(&root, &receipt, "graph_wake_refused")?;
    verify_live_owner_under_lease(
        candidate,
        &engine,
        &receipt,
        owner_proof.as_ref(),
        "graph_wake_refused",
    )?;
    verify_expected_containers(&receipt, expected_containers)?;
    settle_pending_pauses(
        &engine,
        &mut receipt,
        &root,
        false,
        "graph_wake_uncertain",
        &|| Ok(()),
    )?;
    settle_pending_unpauses(
        &engine,
        &mut receipt,
        &root,
        false,
        "graph_wake_uncertain",
        &|| Ok(()),
    )?;

    match receipt.phase.as_str() {
        "ready-observed" => {
            let resources = container_resources(&receipt);
            for resource in &resources {
                require_started_container_id(resource, "graph_wake_uncertain")?;
            }
            let observations = inspect_container_wave(&engine, &receipt, &resources)?;
            let mut services = Vec::with_capacity(resources.len());
            for (resource, maybe_observed) in resources.into_iter().zip(observations) {
                let observed = maybe_observed.ok_or_else(|| {
                    error(
                        "graph_wake_uncertain",
                        format!(
                            "Ready graph container '{}' is absent from the engine.",
                            resource.key
                        ),
                    )
                })?;
                let obs = observation(&observed)?;
                validate_awake_observation(&receipt, resource, obs)?;
                services.push(wake_service_summary(&receipt, resource, obs));
            }
            return Ok(json!({
                "run": run,
                "phase": "ready-observed",
                "containers_unpaused": 0usize,
                "already_awake": true,
                "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                "services": services,
            }));
        }
        SLEEPING | SLEEP_INTENT | WAKE_INTENT => {}
        other => {
            return Err(error(
                "graph_wake_refused",
                format!(
                    "Graph phase '{other}' cannot wake; expected '{SLEEPING}', '{SLEEP_INTENT}', '{WAKE_INTENT}', or 'ready-observed'."
                ),
            ));
        }
    }

    let mut to_unpause = Vec::new();
    {
        let resources = container_resources(&receipt);
        let mut ids = Vec::with_capacity(resources.len());
        for resource in &resources {
            ids.push(require_started_container_id(resource, "graph_wake_uncertain")?.to_owned());
        }
        let observations = inspect_container_wave(&engine, &receipt, &resources)?;
        for ((resource, id), maybe_observed) in resources.into_iter().zip(ids).zip(observations) {
            let observed = maybe_observed.ok_or_else(|| {
                error(
                    "graph_wake_uncertain",
                    format!("Owned container '{}' is absent before wake.", resource.key),
                )
            })?;
            let obs = observation(&observed)?;
            if obs == Observation::Paused {
                to_unpause.push(id);
            } else {
                validate_awake_observation(&receipt, resource, obs)?;
            }
        }
    }

    let unpaused_count = to_unpause.len();
    let mut settled_in_memory = false;
    if to_unpause.is_empty() {
        if receipt.phase != WAKE_INTENT {
            receipt.set_phase(WAKE_INTENT);
            state::write(&root.join("state.json"), &receipt)?;
        }
    } else {
        for chunk in to_unpause.chunks(execution::MAX_WAVE_CONCURRENCY) {
            // Durable intent + wake_pending fence BEFORE any engine unpause effect.
            let mut needs_write = receipt.phase != WAKE_INTENT;
            if receipt.phase != WAKE_INTENT {
                receipt.set_phase(WAKE_INTENT);
            }
            for id in chunk {
                if receipt.wake_pending.insert(id.clone()) {
                    needs_write = true;
                }
            }
            if needs_write {
                state::write(&root.join("state.json"), &receipt)?;
            }
            #[cfg(all(test, target_os = "macos"))]
            maybe_fault("wake-after-arm")?;

            let outcomes = dispatch_unpause_chunk(&engine, chunk);
            let mut cleared_any = false;
            let mut first_error = None;
            for (id, outcome) in outcomes {
                match outcome {
                    PauseOutcome::SettledOk => {
                        if receipt.wake_pending.remove(&id) {
                            cleared_any = true;
                            settled_in_memory = true;
                        }
                    }
                    PauseOutcome::SettledRejected(err) | PauseOutcome::PreSendRefused(err) => {
                        if receipt.wake_pending.remove(&id) {
                            cleared_any = true;
                        }
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                    PauseOutcome::Uncertain(err) => {
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                }
            }
            if let Some(err) = first_error {
                if cleared_any {
                    state::write(&root.join("state.json"), &receipt)?;
                }
                return Err(err);
            }
        }
    }

    // Independent post-effect observation: never claim `ready-observed` while
    // any container is paused or any non-completed service is not running.
    let mut services = Vec::new();
    let verify_result: Result<(), CandidateError> = (|| {
        let resources = container_resources(&receipt);
        let observations = inspect_container_wave(&engine, &receipt, &resources)?;
        services.reserve(resources.len());
        for (resource, maybe_observed) in resources.into_iter().zip(observations) {
            let observed = maybe_observed.ok_or_else(|| {
                error(
                    "graph_wake_uncertain",
                    format!(
                        "Owned container '{}' disappeared during wake verification.",
                        resource.key
                    ),
                )
            })?;
            let obs = observation(&observed)?;
            validate_awake_observation(&receipt, resource, obs)?;
            services.push(wake_service_summary(&receipt, resource, obs));
        }
        Ok(())
    })();
    if let Err(err) = verify_result {
        if settled_in_memory {
            let _ = state::write(&root.join("state.json"), &receipt);
        }
        return Err(err);
    }

    verify_owner_still_running_before_commit(candidate, &engine, &receipt, "graph_wake_refused")?;
    receipt.set_phase("ready-observed");
    state::write(&root.join("state.json"), &receipt)?;

    Ok(json!({
        "run": run,
        "phase": "ready-observed",
        "containers_unpaused": unpaused_count,
        "already_awake": false,
        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "services": services,
    }))
}

fn collect_paused_container_ids(
    engine: &Engine<'_>,
    receipt: &Receipt,
) -> Result<Vec<String>, CandidateError> {
    let mut to_unpause = Vec::new();
    let resources = container_resources(receipt);
    let observations = inspect_container_wave(engine, receipt, &resources)?;
    for maybe_observed in observations {
        let Some(observed) = maybe_observed else {
            continue;
        };
        let state = parse_pause_state(&observed, "graph_wake_uncertain")?;
        if state.paused {
            let id = observed["Id"].as_str().ok_or_else(|| {
                error(
                    "graph_wake_uncertain",
                    "Paused container inspection did not include an immutable Id.",
                )
            })?;
            to_unpause.push(id.to_owned());
        }
    }
    Ok(to_unpause)
}

fn verify_none_paused(engine: &Engine<'_>, receipt: &Receipt) -> Result<(), CandidateError> {
    let resources = container_resources(receipt);
    let observations = inspect_container_wave(engine, receipt, &resources)?;
    for (resource, maybe_observed) in resources.into_iter().zip(observations) {
        let Some(observed) = maybe_observed else {
            continue;
        };
        let state = parse_pause_state(&observed, "graph_wake_uncertain")?;
        if state.paused {
            return Err(error(
                "graph_wake_uncertain",
                format!(
                    "Cleanup thaw failed: container '{}' still reports State.Paused == true.",
                    resource.key
                ),
            ));
        }
    }
    Ok(())
}

/// Thaw gate invoked by `HostRelayRuntime::cleanup` and `cleanup_owned_fenced`
/// whenever a receipt is in `sleep-intent`, `sleeping`, or `wake-intent` (or
/// still holds unsettled `sleep_pending` / `wake_pending` entries).
///
/// - On cross-boot recovery (`cross_boot == true`), prior-boot `dockerd` is
///   gone, so `sleep_pending` and `wake_pending` are cleared immediately.
/// - On the same boot, entries already proven settled by inspection are
///   removed. If any crash-ambiguous `sleep_pending` or `wake_pending` entry
///   remains, cleanup commits `reconciled-cleanup-only` durably first (unless
///   `cleanup-intent` is already active), permanently locking out `sleep` and
///   `wake` for this container generation while keeping pre-enrollment
///   foreground-owner crashes recoverable on the same boot (with peers running)
///   and across a pool stop. It then thaws any currently paused containers and
///   retains the ambiguous pending IDs on disk until `cleanup_owned_impl`
///   commits `cleanup-intent`, removes the containers, and proves absence.
/// - When no ambiguous pending entry exists, cleanup records `wake-intent` and
///   fences its own unpause wave with `wake_pending` before `stop_relay_listener`,
///   `cleanup-intent`, or `shutdown::stop_owned` runs.
pub(super) fn thaw_for_cleanup(
    engine: &Engine<'_>,
    receipt: &mut Receipt,
    root: &std::path::Path,
    cross_boot: bool,
    fence: &impl Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    if !needs_cleanup_thaw(receipt) {
        return Ok(());
    }
    fence()?;
    let mut deferred_settled_sleep = Vec::new();
    let mut deferred_settled_wake = Vec::new();
    let has_ambiguous_pending = if cross_boot {
        let mut changed = false;
        if !receipt.sleep_pending.is_empty() {
            receipt.sleep_pending.clear();
            changed = true;
        }
        if !receipt.wake_pending.is_empty() {
            receipt.wake_pending.clear();
            changed = true;
        }
        if is_sleep_phase(&receipt.phase) && receipt.phase != WAKE_INTENT {
            receipt.set_phase(WAKE_INTENT);
            changed = true;
        }
        if changed {
            state::write(&root.join("state.json"), receipt)?;
        }
        #[cfg(all(test, target_os = "macos"))]
        maybe_fault("thaw-after-cross-boot-clear")?;
        false
    } else {
        let settled_sleep = if !receipt.sleep_pending.is_empty() {
            inspect_settled_pending(
                engine,
                receipt,
                &receipt.sleep_pending,
                "graph_wake_uncertain",
                "Recorded pending pause container ID is not present in the receipt.",
                |state| state.paused || (!state.running && !state.restarting),
            )?
        } else {
            Vec::new()
        };
        let settled_wake = if !receipt.wake_pending.is_empty() {
            inspect_settled_pending(
                engine,
                receipt,
                &receipt.wake_pending,
                "graph_wake_uncertain",
                "Recorded pending unpause container ID is not present in the receipt.",
                |state| !state.paused || (!state.running && !state.restarting),
            )?
        } else {
            Vec::new()
        };
        let remaining_sleep = receipt
            .sleep_pending
            .len()
            .saturating_sub(settled_sleep.len());
        let remaining_wake = receipt
            .wake_pending
            .len()
            .saturating_sub(settled_wake.len());
        let ambiguous = remaining_sleep > 0 || remaining_wake > 0;
        let phase_retains_thaw_gate =
            is_sleep_phase(&receipt.phase) || receipt.phase == "reconciled-cleanup-only";
        if ambiguous || phase_retains_thaw_gate {
            let mut changed = false;
            for id in settled_sleep {
                if receipt.sleep_pending.remove(&id) {
                    changed = true;
                }
            }
            for id in settled_wake {
                if receipt.wake_pending.remove(&id) {
                    changed = true;
                }
            }
            if changed {
                fence()?;
                state::write(&root.join("state.json"), receipt)?;
                #[cfg(all(test, target_os = "macos"))]
                maybe_fault("thaw-after-clearing-pending")?;
            }
        } else {
            // Non-sleep cleanup phases such as `cleanup-intent` only re-enter
            // `thaw_for_cleanup` while pending sets remain non-empty; keep the
            // settled IDs durable on disk until `verify_none_paused` succeeds.
            deferred_settled_sleep = settled_sleep;
            deferred_settled_wake = settled_wake;
        }
        ambiguous
    };

    let to_unpause = collect_paused_container_ids(engine, receipt)?;

    if has_ambiguous_pending {
        // Permanently lock out `sleep` and `wake` for this container generation
        // before overriding any crash-ambiguous pending entry. Commit
        // `reconciled-cleanup-only` (unless `cleanup-intent` is already active)
        // so a foreground-owner crash before relay cleanup enrollment remains
        // selectable by same-boot and cross-boot dead-owner recovery. Pending
        // IDs stay recorded until `cleanup_owned_impl` proves container absence.
        if !matches!(
            receipt.phase.as_str(),
            "cleanup-intent" | "reconciled-cleanup-only"
        ) {
            fence()?;
            receipt.set_phase("reconciled-cleanup-only");
            state::write(&root.join("state.json"), receipt)?;
            #[cfg(all(test, target_os = "macos"))]
            maybe_fault("thaw-after-ambiguous-lockout")?;
        }
        for chunk in to_unpause.chunks(execution::MAX_WAVE_CONCURRENCY) {
            fence()?;
            for (_, outcome) in dispatch_unpause_chunk(engine, chunk) {
                match outcome {
                    PauseOutcome::SettledOk => {}
                    PauseOutcome::SettledRejected(err)
                    | PauseOutcome::PreSendRefused(err)
                    | PauseOutcome::Uncertain(err) => return Err(err),
                }
            }
        }
        verify_none_paused(engine, receipt)?;
        return Ok(());
    }

    let has_deferred_clear =
        !deferred_settled_sleep.is_empty() || !deferred_settled_wake.is_empty();
    if !is_sleep_phase(&receipt.phase) && to_unpause.is_empty() && !has_deferred_clear {
        return Ok(());
    }

    let mut settled_in_memory = false;
    if to_unpause.is_empty() {
        if is_sleep_phase(&receipt.phase) && receipt.phase != WAKE_INTENT {
            fence()?;
            receipt.set_phase(WAKE_INTENT);
            state::write(&root.join("state.json"), receipt)?;
        }
    } else {
        for chunk in to_unpause.chunks(execution::MAX_WAVE_CONCURRENCY) {
            fence()?;
            let mut needs_write = is_sleep_phase(&receipt.phase) && receipt.phase != WAKE_INTENT;
            if needs_write {
                receipt.set_phase(WAKE_INTENT);
            }
            for id in chunk {
                if receipt.wake_pending.insert(id.clone()) {
                    needs_write = true;
                }
            }
            if needs_write {
                state::write(&root.join("state.json"), receipt)?;
            }
            fence()?;
            let outcomes = dispatch_unpause_chunk(engine, chunk);
            let mut cleared_any = false;
            let mut first_error = None;
            for (id, outcome) in outcomes {
                match outcome {
                    PauseOutcome::SettledOk => {
                        if receipt.wake_pending.remove(&id) {
                            cleared_any = true;
                            settled_in_memory = true;
                        }
                    }
                    PauseOutcome::SettledRejected(err) | PauseOutcome::PreSendRefused(err) => {
                        if receipt.wake_pending.remove(&id) {
                            cleared_any = true;
                        }
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                    PauseOutcome::Uncertain(err) => {
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                }
            }
            if let Some(err) = first_error {
                if cleared_any {
                    let _ = state::write(&root.join("state.json"), receipt);
                }
                return Err(err);
            }
        }
    }

    let verified = verify_none_paused(engine, receipt);
    if verified.is_ok() && has_deferred_clear {
        for id in deferred_settled_sleep {
            if receipt.sleep_pending.remove(&id) {
                settled_in_memory = true;
            }
        }
        for id in deferred_settled_wake {
            if receipt.wake_pending.remove(&id) {
                settled_in_memory = true;
            }
        }
    }
    if settled_in_memory {
        fence()?;
        state::write(&root.join("state.json"), receipt)?;
    }
    verified
}

/// Bounded thaw-on-retry used only during cleanup when `sleep_pending` is
/// non-empty and a real delayed `POST /pause` lands right before
/// `stop_relay_listener` or `shutdown::stop_owned`. Returns `Ok(true)` if at
/// least one container was found paused and unpaused.
pub(super) fn thaw_paused_for_cleanup_retry(
    engine: &Engine<'_>,
    receipt: &Receipt,
    fence: &impl Fn() -> Result<(), CandidateError>,
) -> Result<bool, CandidateError> {
    let to_unpause = collect_paused_container_ids(engine, receipt)?;
    if to_unpause.is_empty() {
        return Ok(false);
    }
    for chunk in to_unpause.chunks(execution::MAX_WAVE_CONCURRENCY) {
        fence()?;
        for (_, outcome) in dispatch_unpause_chunk(engine, chunk) {
            match outcome {
                PauseOutcome::SettledOk => {}
                PauseOutcome::SettledRejected(err)
                | PauseOutcome::PreSendRefused(err)
                | PauseOutcome::Uncertain(err) => return Err(err),
            }
        }
    }
    verify_none_paused(engine, receipt)?;
    Ok(true)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::provider::{
        Profile, artifact, engine::fixture::with_provider, state as provider_state,
    };
    use std::{cell::RefCell, os::unix::fs::PermissionsExt, rc::Rc};

    struct TestProvider {
        home: PathBuf,
        alias: (PathBuf, PathBuf),
        candidate: Candidate,
        owner: String,
    }

    impl TestProvider {
        fn new(label: &str) -> Self {
            let home = std::env::temp_dir().join(format!(
                "{label}-{}-{}",
                std::process::id(),
                crate::node::now()
            ));
            fs::create_dir_all(&home).unwrap();
            fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
            let home = fs::canonicalize(&home).unwrap();
            let candidate = Candidate::discover(&home).unwrap();
            let mut owner = provider_state::Owner::create_with_project_share(
                &candidate,
                Profile::Research,
                None,
                Default::default(),
                None,
                None,
            )
            .unwrap();
            let alias = (
                owner.short_home.clone(),
                candidate.state_root.join("run/smolvm/home"),
            );
            owner.phase = "running".into();
            owner.guest_boot_id = Some("a1234567-1234-4123-8123-a12345678901".into());
            owner.save(&candidate).unwrap();
            drop(provider_state::Lock::acquire(&candidate.state_root.join("run/smolvm")).unwrap());
            let token = owner.token.clone();
            Self {
                home,
                alias,
                candidate,
                owner: token,
            }
        }
    }

    impl Drop for TestProvider {
        fn drop(&mut self) {
            if fs::read_link(&self.alias.0).is_ok_and(|target| target == self.alias.1) {
                let _ = fs::remove_file(&self.alias.0);
            }
            let _ = fs::remove_dir_all(&self.home);
        }
    }

    fn mkdir_private(path: &std::path::Path) {
        fs::create_dir_all(path).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn test_run_id() -> &'static str {
        "0123456789abcdef0123456789abcdef"
    }

    fn test_container_id(ch: char) -> String {
        std::iter::repeat_n(ch, 64).collect()
    }

    fn test_image() -> String {
        format!("sha256:{}", "9".repeat(64))
    }

    fn make_receipt(
        provider: &TestProvider,
        phase: &str,
        services: &[(&str, &str, Condition)],
    ) -> (Receipt, PathBuf) {
        let candidate = &provider.candidate;
        let run = test_run_id();
        let namespace = "a".repeat(64);
        let plan_id = "b".repeat(64);
        let image = test_image();
        let mut resources = BTreeMap::new();
        let mut readiness = BTreeMap::new();
        for (idx, (service, id, condition)) in services.iter().enumerate() {
            readiness.insert((*service).to_owned(), *condition);
            resources.insert(
                format!("container:{service}"),
                Resource {
                    kind: Kind::Container,
                    key: (*service).to_owned(),
                    name: format!("hkg-{run}-container-{idx}"),
                    phase: "started".into(),
                    id: Some((*id).to_owned()),
                    image: Some(image.clone()),
                    cache: None,
                    cache_provenance: None,
                    disposable_caches: Vec::new(),
                    outbound: false,
                    networks: None,
                    routing: None,
                    loopback_ports: Vec::new(),
                    restart_policy: None,
                    cleanup_observed_create: false,
                    amd64_emulation: None,
                },
            );
        }
        let receipt = Receipt {
            started_from: (phase == STARTED_OBSERVED).then(|| "preparing".into()),
            extending: BTreeSet::new(),
            sleep_pending: BTreeSet::new(),
            wake_pending: BTreeSet::new(),
            startup_failure: None,
            normalized_input: None,
            input_plan_id: None,
            relay_startup: None,
            relay_cleanup: None,
            probes: BTreeMap::new(),
            version: 1,
            run: run.into(),
            owner: provider.owner.clone(),
            namespace,
            plan_id,
            phase: phase.into(),
            environment_attached: false,
            initializer_cache_release: BTreeMap::new(),
            source: None,
            readiness,
            resources,
        };
        let root = candidate.state_root.join("run/graphs").join(run);
        mkdir_private(&candidate.state_root.join("run"));
        mkdir_private(&candidate.state_root.join("run/graphs"));
        mkdir_private(&root);
        provider_state::write(&root.join("state.json"), &receipt).unwrap();
        (receipt, root)
    }

    fn container_json(receipt: &Receipt, service: &str, running: bool, paused: bool) -> Value {
        let resource = &receipt.resources[&format!("container:{service}")];
        let id = resource.id.as_deref().unwrap();
        let lbls = expected_labels(receipt, resource);
        let status = if paused {
            "paused"
        } else if running {
            "running"
        } else {
            "exited"
        };
        json!({
            "Id": id,
            "Name": format!("/{}", resource.name),
            "Image": resource.image,
            "Config": {
                "Labels": lbls,
                "StopTimeout": 10,
                "StopSignal": "SIGTERM",
            },
            "HostConfig": {
                "Memory": 0,
                "NanoCpus": 0,
                "RestartPolicy": { "Name": "no", "MaximumRetryCount": 0 },
            },
            "State": {
                "Status": status,
                "Running": running,
                "Paused": paused,
                "Restarting": false,
                "OOMKilled": false,
                "Dead": false,
                "Pid": if running { 42 } else { 0 },
                "ExitCode": 0,
            }
        })
    }

    fn version_reply() -> Value {
        json!({
            "Version": artifact::ENGINE_VERSION,
            "Os": "linux",
            "Arch": "arm64",
            "ApiVersion": "1.53",
        })
    }

    fn write_phases(writes: &[Vec<u8>]) -> Vec<String> {
        writes
            .iter()
            .map(|bytes| {
                serde_json::from_slice::<Value>(bytes).unwrap()["phase"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn sleep_and_wake_write_durable_intents_before_effects_and_verify_independently() {
        let provider = TestProvider::new("hack-sleep-happy");
        let candidate = &provider.candidate;
        let web_id = test_container_id('1');
        let db_id = test_container_id('2');
        let init_id = test_container_id('3');
        let (receipt, root) = make_receipt(
            &provider,
            "ready-observed",
            &[
                ("web", &web_id, Condition::Started),
                ("db", &db_id, Condition::Healthy),
                ("migrate", &init_id, Condition::Completed),
            ],
        );

        let states = Rc::new(RefCell::new(BTreeMap::from([
            (web_id.clone(), (true, false)),
            (db_id.clone(), (true, false)),
            (init_id.clone(), (false, false)),
        ])));
        let events = Rc::new(RefCell::new(Vec::<String>::new()));

        let receipt_clone = receipt.clone();
        let states_req = Rc::clone(&states);
        let events_req = Rc::clone(&events);
        let root_req = root.clone();
        let (sleep_out, sleep_writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path.ends_with("/json") {
                    for service in ["web", "db", "migrate"] {
                        let id = receipt_clone.resources[&format!("container:{service}")]
                            .id
                            .as_deref()
                            .unwrap();
                        if path == format!("/v1.53/containers/{id}/json") {
                            let (running, paused) = states_req.borrow()[id];
                            return Ok(container_json(&receipt_clone, service, running, paused));
                        }
                    }
                }
                if method == Method::POST && path.ends_with("/pause") {
                    // Durable intent + sleep_pending MUST already be committed on disk before any pause effect.
                    let on_disk: Receipt =
                        provider_state::read(&root_req.join("state.json")).unwrap();
                    assert_eq!(on_disk.phase, SLEEP_INTENT);
                    let id = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .strip_suffix("/pause")
                        .unwrap();
                    assert!(on_disk.sleep_pending.contains(id));
                    events_req.borrow_mut().push(format!("pause:{id}"));
                    states_req.borrow_mut().get_mut(id).unwrap().1 = true;
                    return Ok(Value::Null);
                }
                panic!("unexpected sleep request {method} {path}");
            },
            |_, _, _| panic!("sleep must not trigger uncoordinated guest exec reclaim"),
            || sleep(candidate, test_run_id()).unwrap(),
        );

        assert_eq!(sleep_out["phase"], SLEEPING);
        assert_eq!(sleep_out["containers_paused"], 2);
        assert_eq!(sleep_out["already_sleeping"], false);
        assert_eq!(write_phases(&sleep_writes), vec![SLEEP_INTENT, SLEEPING]);
        assert_eq!(
            *events.borrow(),
            vec![format!("pause:{db_id}"), format!("pause:{web_id}")]
        );
        let on_disk: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert!(on_disk.sleep_pending.is_empty());

        // Idempotent second sleep dispatches zero pause requests.
        let receipt_clone = receipt.clone();
        let states_req = Rc::clone(&states);
        let (idem_sleep, idem_writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path.ends_with("/json") {
                    for service in ["web", "db", "migrate"] {
                        let id = receipt_clone.resources[&format!("container:{service}")]
                            .id
                            .as_deref()
                            .unwrap();
                        if path == format!("/v1.53/containers/{id}/json") {
                            let (running, paused) = states_req.borrow()[id];
                            return Ok(container_json(&receipt_clone, service, running, paused));
                        }
                    }
                }
                panic!("unexpected idempotent sleep request {method} {path}");
            },
            |_, _, _| panic!("idempotent sleep should not run guest exec"),
            || sleep(candidate, test_run_id()).unwrap(),
        );
        assert_eq!(idem_sleep["phase"], SLEEPING);
        assert_eq!(idem_sleep["containers_paused"], 2);
        assert_eq!(idem_sleep["already_sleeping"], true);
        assert!(idem_writes.is_empty());

        // Wake transitions sleeping -> wake-intent -> ready-observed.
        let wake_events = Rc::new(RefCell::new(Vec::<String>::new()));
        let receipt_clone = receipt.clone();
        let states_req = Rc::clone(&states);
        let wake_events_req = Rc::clone(&wake_events);
        let root_req = root.clone();
        let (wake_out, wake_writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path.ends_with("/json") {
                    for service in ["web", "db", "migrate"] {
                        let id = receipt_clone.resources[&format!("container:{service}")]
                            .id
                            .as_deref()
                            .unwrap();
                        if path == format!("/v1.53/containers/{id}/json") {
                            let (running, paused) = states_req.borrow()[id];
                            return Ok(container_json(&receipt_clone, service, running, paused));
                        }
                    }
                }
                if method == Method::POST && path.ends_with("/unpause") {
                    let on_disk: Receipt =
                        provider_state::read(&root_req.join("state.json")).unwrap();
                    assert_eq!(on_disk.phase, WAKE_INTENT);
                    let id = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .strip_suffix("/unpause")
                        .unwrap();
                    wake_events_req.borrow_mut().push(format!("unpause:{id}"));
                    states_req.borrow_mut().get_mut(id).unwrap().1 = false;
                    return Ok(Value::Null);
                }
                panic!("unexpected wake request {method} {path}");
            },
            |_, _, _| String::new(),
            || wake(candidate, test_run_id()).unwrap(),
        );
        assert_eq!(wake_out["phase"], "ready-observed");
        assert_eq!(wake_out["containers_unpaused"], 2);
        assert_eq!(wake_out["already_awake"], false);
        let expected_services = json!([
            {
                "service": "db",
                "container": db_id,
                "state": "running",
                "health": "none",
                "readiness": "healthy",
                "exit_code": null,
            },
            {
                "service": "migrate",
                "container": init_id,
                "state": "exited",
                "health": null,
                "readiness": "completed",
                "exit_code": 0,
            },
            {
                "service": "web",
                "container": web_id,
                "state": "running",
                "health": "none",
                "readiness": "started",
                "exit_code": null,
            },
        ]);
        assert_eq!(wake_out["services"], expected_services);
        assert_eq!(
            write_phases(&wake_writes),
            vec![WAKE_INTENT, "ready-observed"]
        );
        assert_eq!(
            *wake_events.borrow(),
            vec![format!("unpause:{db_id}"), format!("unpause:{web_id}")]
        );

        // Idempotent second wake dispatches zero unpause requests.
        let receipt_clone = receipt.clone();
        let states_req = Rc::clone(&states);
        let (idem_wake, idem_wake_writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path.ends_with("/json") {
                    for service in ["web", "db", "migrate"] {
                        let id = receipt_clone.resources[&format!("container:{service}")]
                            .id
                            .as_deref()
                            .unwrap();
                        if path == format!("/v1.53/containers/{id}/json") {
                            let (running, paused) = states_req.borrow()[id];
                            return Ok(container_json(&receipt_clone, service, running, paused));
                        }
                    }
                }
                panic!("unexpected idempotent wake request {method} {path}");
            },
            |_, _, _| String::new(),
            || wake(candidate, test_run_id()).unwrap(),
        );
        assert_eq!(idem_wake["phase"], "ready-observed");
        assert_eq!(idem_wake["containers_unpaused"], 0);
        assert_eq!(idem_wake["already_awake"], true);
        assert_eq!(idem_wake["services"], expected_services);
        assert!(idem_wake_writes.is_empty());
    }

    #[test]
    fn crash_recovery_from_sleep_intent_and_wake_intent_only_touches_remaining_containers() {
        let provider = TestProvider::new("hack-sleep-crash");
        let candidate = &provider.candidate;
        let a_id = test_container_id('a');
        let b_id = test_container_id('b');
        let (receipt, root) = make_receipt(
            &provider,
            SLEEP_INTENT,
            &[
                ("alpha", &a_id, Condition::Started),
                ("beta", &b_id, Condition::Started),
            ],
        );

        // Simulate crash mid-sleep: alpha already paused, beta still running.
        let states = Rc::new(RefCell::new(BTreeMap::from([
            (a_id.clone(), (true, true)),
            (b_id.clone(), (true, false)),
        ])));
        let calls = Rc::new(RefCell::new(Vec::<String>::new()));

        let receipt_clone = receipt.clone();
        let states_req = Rc::clone(&states);
        let calls_req = Rc::clone(&calls);
        let (out, writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path.ends_with("/json") {
                    for service in ["alpha", "beta"] {
                        let id = receipt_clone.resources[&format!("container:{service}")]
                            .id
                            .as_deref()
                            .unwrap();
                        if path == format!("/v1.53/containers/{id}/json") {
                            let (running, paused) = states_req.borrow()[id];
                            return Ok(container_json(&receipt_clone, service, running, paused));
                        }
                    }
                }
                if method == Method::POST && path.ends_with("/pause") {
                    let id = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .strip_suffix("/pause")
                        .unwrap();
                    calls_req.borrow_mut().push(id.to_owned());
                    states_req.borrow_mut().get_mut(id).unwrap().1 = true;
                    return Ok(Value::Null);
                }
                panic!("unexpected recovery sleep request {method} {path}");
            },
            |_, _, _| String::new(),
            || sleep(candidate, test_run_id()).unwrap(),
        );
        assert_eq!(out["phase"], SLEEPING);
        assert_eq!(*calls.borrow(), vec![b_id.clone()]);
        assert_eq!(write_phases(&writes), vec![SLEEP_INTENT, SLEEPING]);

        // Now simulate crash mid-wake: write wake-intent with alpha unpaused and beta still paused.
        let mut wake_receipt = receipt.clone();
        wake_receipt.set_phase(WAKE_INTENT);
        provider_state::write(&root.join("state.json"), &wake_receipt).unwrap();
        states.borrow_mut().insert(a_id.clone(), (true, false));
        states.borrow_mut().insert(b_id.clone(), (true, true));
        calls.borrow_mut().clear();

        let receipt_clone = wake_receipt.clone();
        let states_req = Rc::clone(&states);
        let calls_req = Rc::clone(&calls);
        let (wake_out, wake_writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path.ends_with("/json") {
                    for service in ["alpha", "beta"] {
                        let id = receipt_clone.resources[&format!("container:{service}")]
                            .id
                            .as_deref()
                            .unwrap();
                        if path == format!("/v1.53/containers/{id}/json") {
                            let (running, paused) = states_req.borrow()[id];
                            return Ok(container_json(&receipt_clone, service, running, paused));
                        }
                    }
                }
                if method == Method::POST && path.ends_with("/unpause") {
                    let id = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .strip_suffix("/unpause")
                        .unwrap();
                    calls_req.borrow_mut().push(id.to_owned());
                    states_req.borrow_mut().get_mut(id).unwrap().1 = false;
                    return Ok(Value::Null);
                }
                panic!("unexpected recovery wake request {method} {path}");
            },
            |_, _, _| String::new(),
            || wake(candidate, test_run_id()).unwrap(),
        );
        assert_eq!(wake_out["phase"], "ready-observed");
        assert_eq!(wake_out["containers_unpaused"], 1);
        assert_eq!(*calls.borrow(), vec![b_id]);
        assert_eq!(
            write_phases(&wake_writes),
            vec![WAKE_INTENT, "ready-observed"]
        );
    }

    #[test]
    fn post_effect_observation_refuses_claiming_sleeping_or_ready_without_proof() {
        let provider = TestProvider::new("hack-sleep-unverified");
        let candidate = &provider.candidate;
        let web_id = test_container_id('c');
        let (receipt, root) = make_receipt(
            &provider,
            "ready-observed",
            &[("web", &web_id, Condition::Started)],
        );

        // Engine acknowledges POST /pause but keeps reporting State.Paused == false.
        let receipt_clone = receipt.clone();
        let (err, writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id}/json") {
                    return Ok(container_json(&receipt_clone, "web", true, false));
                }
                if method == Method::POST && path == format!("/v1.53/containers/{web_id}/pause") {
                    return Ok(Value::Null);
                }
                panic!("unexpected request {method} {path}");
            },
            |_, _, _| panic!("sleep must not trigger guest exec"),
            || sleep(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(err.code, "graph_sleep_uncertain");
        assert_eq!(write_phases(&writes), vec![SLEEP_INTENT, SLEEP_INTENT]);
        let on_disk: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(on_disk.phase, SLEEP_INTENT);
        assert!(on_disk.sleep_pending.is_empty());

        // Engine acknowledges POST /unpause but keeps reporting State.Paused == true.
        let web_id = test_container_id('c');
        let receipt_clone = receipt.clone();
        let (wake_err, wake_writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id}/json") {
                    return Ok(container_json(&receipt_clone, "web", true, true));
                }
                if method == Method::POST && path == format!("/v1.53/containers/{web_id}/unpause") {
                    return Ok(Value::Null);
                }
                panic!("unexpected request {method} {path}");
            },
            |_, _, _| String::new(),
            || wake(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(wake_err.code, "graph_wake_uncertain");
        assert_eq!(write_phases(&wake_writes), vec![WAKE_INTENT, WAKE_INTENT]);
        let on_disk: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(on_disk.phase, WAKE_INTENT);
        assert!(on_disk.wake_pending.is_empty());
    }

    #[test]
    fn sleep_and_wake_refuse_disallowed_phases_and_pending_journals() {
        let provider = TestProvider::new("hack-sleep-refuse");
        let candidate = &provider.candidate;
        let web_id = test_container_id('d');

        for phase in [
            "preparing",
            "restoring",
            "restarting",
            STARTED_OBSERVED,
            "failed-retained",
            "cleanup-intent",
            "stopped-data-retained",
            "removed",
            "reconciled-cleanup-only",
            WAKE_INTENT,
        ] {
            let (_receipt, root) =
                make_receipt(&provider, phase, &[("web", &web_id, Condition::Started)]);
            let (err, writes) = with_provider(
                candidate,
                root.join("state.json"),
                move |method, path, _| {
                    if method == Method::GET && path == "/version" {
                        return Ok(version_reply());
                    }
                    panic!(
                        "disallowed sleep phase '{phase}' must refuse before engine calls: {method} {path}"
                    );
                },
                |_, _, _| String::new(),
                || sleep(candidate, test_run_id()).unwrap_err(),
            );
            assert_eq!(err.code, "graph_sleep_refused", "phase={phase}");
            assert!(writes.is_empty(), "phase={phase}");
        }

        // Pending journal refuses both sleep and wake before any engine effect.
        let (_receipt, root) = make_receipt(
            &provider,
            "ready-observed",
            &[("web", &web_id, Condition::Started)],
        );
        std::fs::write(root.join("state.pending"), b"{}").unwrap();
        let (err, writes) = with_provider(
            candidate,
            root.join("state.json"),
            |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                panic!("pending journal must refuse before engine calls: {method} {path}");
            },
            |_, _, _| String::new(),
            || sleep(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(err.code, "graph_journal_uncertain");
        assert!(writes.is_empty());
    }

    #[test]
    fn graph_cleanup_thaws_sleeping_containers_before_cleanup_intent_and_stop() {
        let provider = TestProvider::new("hack-sleep-cleanup-thaw");
        let candidate = &provider.candidate;
        let web_id = test_container_id('e');
        let (receipt, root) =
            make_receipt(&provider, SLEEPING, &[("web", &web_id, Condition::Started)]);

        // Container starts paused; unpausing transitions it to exited so shutdown::stop_owned
        // validates State.Paused == false and proceeds through full container deletion cleanly
        // without opening a live stop transport.
        let state = Rc::new(RefCell::new((true, true, true))); // (present, running, paused)
        let actions = Rc::new(RefCell::new(Vec::<String>::new()));

        let receipt_clone = receipt.clone();
        let state_req = Rc::clone(&state);
        let actions_req = Rc::clone(&actions);
        let root_req = root.clone();
        let web_id_req = web_id.clone();
        let (cleaned, writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    let (present, running, paused) = *state_req.borrow();
                    if !present {
                        return Err(CandidateError::new("engine_not_found", "removed"));
                    }
                    return Ok(container_json(&receipt_clone, "web", running, paused));
                }
                if method == Method::POST
                    && path == format!("/v1.53/containers/{web_id_req}/unpause")
                {
                    let on_disk: Receipt =
                        provider_state::read(&root_req.join("state.json")).unwrap();
                    assert_eq!(
                        on_disk.phase, WAKE_INTENT,
                        "wake-intent must be durable before unpause"
                    );
                    actions_req.borrow_mut().push("unpause".into());
                    *state_req.borrow_mut() = (true, false, false);
                    return Ok(Value::Null);
                }
                if method == Method::DELETE
                    && path == format!("/v1.53/containers/{web_id_req}?v=true")
                {
                    let on_disk: Receipt =
                        provider_state::read(&root_req.join("state.json")).unwrap();
                    assert_eq!(
                        on_disk.phase, "cleanup-intent",
                        "cleanup-intent must be durable before container delete"
                    );
                    actions_req.borrow_mut().push("delete".into());
                    state_req.borrow_mut().0 = false;
                    return Ok(Value::Null);
                }
                panic!("unexpected cleanup request {method} {path}");
            },
            |_, _, _| STORAGE_BARRIER_DONE.into(),
            || cleanup(candidate, test_run_id(), false).unwrap(),
        );

        assert_eq!(cleaned.phase, "stopped-data-retained");
        assert!(cleaned.wake_pending.is_empty());
        assert_eq!(*actions.borrow(), vec!["unpause", "delete"]);
        assert_eq!(
            write_phases(&writes),
            vec![
                WAKE_INTENT,
                WAKE_INTENT,
                "cleanup-intent",
                "stopped-data-retained"
            ]
        );
    }

    #[test]
    fn graph_cleanup_refuses_before_cleanup_intent_if_thaw_cannot_prove_unpaused() {
        let provider = TestProvider::new("hack-sleep-cleanup-thaw-fail");
        let candidate = &provider.candidate;
        let web_id = test_container_id('f');
        let (receipt, root) =
            make_receipt(&provider, SLEEPING, &[("web", &web_id, Condition::Started)]);

        let receipt_clone = receipt.clone();
        let web_id_req = web_id.clone();
        let (err, writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(&receipt_clone, "web", true, true));
                }
                if method == Method::POST
                    && path == format!("/v1.53/containers/{web_id_req}/unpause")
                {
                    return Ok(Value::Null);
                }
                panic!("cleanup must stop before delete when thaw fails: {method} {path}");
            },
            |_, _, _| String::new(),
            || cleanup(candidate, test_run_id(), false).unwrap_err(),
        );

        assert_eq!(err.code, "graph_wake_uncertain");
        assert_eq!(write_phases(&writes), vec![WAKE_INTENT, WAKE_INTENT]);
    }

    #[test]
    fn wake_and_sleep_refuse_same_boot_foreground_owner_loss_without_mutating_receipt() {
        let provider = TestProvider::new("hack-sleep-owner-loss");
        let candidate = &provider.candidate;
        let web_id = test_container_id('1');
        let (mut receipt, root) =
            make_receipt(&provider, SLEEPING, &[("web", &web_id, Condition::Started)]);
        // owner-root: path-only
        let control_root = startup::control_root(
            &candidate.state_root,
            &provider.owner,
            Some("a1234567-1234-4123-8123-a12345678901"),
            Some(&receipt.run),
        )
        .unwrap();
        receipt.relay_startup = Some(startup::Startup {
            control_only: true,
            guest_root: None,
            control_root,
            control_generation: None,
            artifact: "0".repeat(64),
            services: BTreeMap::new(),
        });
        provider_state::write(&root.join("state.json"), &receipt).unwrap();

        // Foreground owner is dead (no published owner socket) -> wake MUST refuse pre-lease.
        let (err, writes) = with_provider(
            candidate,
            root.join("state.json"),
            |method, path, _| {
                panic!(
                    "dead foreground owner must refuse wake before engine calls: {method} {path}"
                )
            },
            |_, _, _| String::new(),
            || wake(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(err.code, "graph_wake_refused");
        assert!(writes.is_empty());
        let on_disk: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(on_disk.phase, SLEEPING);

        // Same-boot owner loss on ready-observed -> sleep MUST also refuse pre-lease.
        receipt.set_phase("ready-observed");
        provider_state::write(&root.join("state.json"), &receipt).unwrap();
        let (sleep_err, sleep_writes) = with_provider(
            candidate,
            root.join("state.json"),
            |method, path, _| {
                panic!(
                    "dead foreground owner must refuse sleep before engine calls: {method} {path}"
                )
            },
            |_, _, _| String::new(),
            || sleep(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(sleep_err.code, "graph_sleep_refused");
        assert!(sleep_writes.is_empty());
        let on_disk: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(on_disk.phase, "ready-observed");
    }

    #[test]
    fn wake_refuses_peer_boot_with_same_incarnation_and_old_ids() {
        let provider = TestProvider::new("hack-sleep-peer-boot");
        let candidate = &provider.candidate;
        let web_id = test_container_id('2');
        let (mut receipt, root) =
            make_receipt(&provider, SLEEPING, &[("web", &web_id, Condition::Started)]);
        // Receipt belongs to an ENDED previous VM boot with the same runtime incarnation.
        let old_boot = "00000000-0000-4000-8000-000000000001";
        // owner-root: path-only
        let old_control_root = startup::control_root(
            &candidate.state_root,
            &provider.owner,
            Some(old_boot),
            Some(&receipt.run),
        )
        .unwrap();
        receipt.relay_startup = Some(startup::Startup {
            control_only: true,
            guest_root: None,
            control_root: old_control_root,
            control_generation: None,
            artifact: "0".repeat(64),
            services: BTreeMap::new(),
        });
        provider_state::write(&root.join("state.json"), &receipt).unwrap();

        // 1. Public wake() refuses pre-lease and leaves the old receipt untouched for cross-boot recovery.
        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let (err, writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    // Peer boot exposes old Docker IDs as running/unpaused!
                    return Ok(container_json(&receipt_req, "web", true, false));
                }
                panic!("peer boot wake must refuse before mutating engine: {method} {path}");
            },
            |_, _, _| String::new(),
            || wake(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(err.code, "graph_wake_refused");
        assert!(writes.is_empty());
        let on_disk: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(on_disk.phase, SLEEPING);

        // 2. Even under the provider lease with a pre-existing OwnerProof, control_root boot mismatch refuses.
        let generation = foreground::redelivery::generation(&receipt).unwrap();
        let proof = OwnerProof {
            generation,
            plan: receipt.plan_id.clone(),
        };
        let (under_err, _) = with_provider(
            candidate,
            root.join("state.json"),
            |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                panic!("unexpected request {method} {path}");
            },
            |_, _, _| String::new(),
            || {
                let engine = Engine::connect(candidate).unwrap();
                verify_live_owner_under_lease(
                    candidate,
                    &engine,
                    &receipt,
                    Some(&proof),
                    "graph_wake_refused",
                )
                .unwrap_err()
            },
        );
        assert_eq!(under_err.code, "graph_wake_refused");
        assert!(under_err.message.contains("ended VM boot"));
    }

    #[test]
    fn wake_refuses_committing_ready_observed_when_non_completed_service_exited() {
        let provider = TestProvider::new("hack-wake-exited");
        let candidate = &provider.candidate;
        let web_id = test_container_id('3');
        let init_id = test_container_id('4');
        let (receipt, root) = make_receipt(
            &provider,
            SLEEPING,
            &[
                ("web", &web_id, Condition::Started),
                ("migrate", &init_id, Condition::Completed),
            ],
        );

        // Case 1: web already exited before unpause -> refuse before committing wake-intent/ready-observed.
        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let init_id_req = init_id.clone();
        let (err, writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(&receipt_req, "web", false, false));
                }
                if method == Method::GET && path == format!("/v1.53/containers/{init_id_req}/json")
                {
                    return Ok(container_json(&receipt_req, "migrate", false, false));
                }
                panic!("unexpected request {method} {path}");
            },
            |_, _, _| String::new(),
            || wake(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(err.code, "graph_wake_uncertain");
        assert!(writes.is_empty());
        let on_disk: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(on_disk.phase, SLEEPING);

        // Case 2: web is paused before wake, unpauses, then immediately exits -> keeps wake-intent, never ready-observed.
        let unpaused = Rc::new(RefCell::new(false));
        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let init_id_req = init_id.clone();
        let unpaused_req = Rc::clone(&unpaused);
        let (err2, writes2) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    let is_unpaused = *unpaused_req.borrow();
                    return Ok(container_json(
                        &receipt_req,
                        "web",
                        !is_unpaused,
                        !is_unpaused,
                    ));
                }
                if method == Method::GET && path == format!("/v1.53/containers/{init_id_req}/json")
                {
                    return Ok(container_json(&receipt_req, "migrate", false, false));
                }
                if method == Method::POST
                    && path == format!("/v1.53/containers/{web_id_req}/unpause")
                {
                    *unpaused_req.borrow_mut() = true;
                    return Ok(Value::Null);
                }
                panic!("unexpected request {method} {path}");
            },
            |_, _, _| String::new(),
            || wake(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(err2.code, "graph_wake_uncertain");
        assert_eq!(write_phases(&writes2), vec![WAKE_INTENT, WAKE_INTENT]);
        let on_disk: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(on_disk.phase, WAKE_INTENT);
        assert!(on_disk.wake_pending.is_empty());
    }

    #[test]
    fn unsettled_pause_blocks_wake_and_cleanup_until_effect_settles_and_cross_boot_clears() {
        let provider = TestProvider::new("hack-sleep-pending");
        let candidate = &provider.candidate;
        let web_id = test_container_id('5');
        let (receipt, root) = make_receipt(
            &provider,
            "ready-observed",
            &[("web", &web_id, Condition::Started)],
        );

        // Step 1: sleep dispatches POST /pause, which is accepted by engine but whose
        // HTTP reply is lost (transport timeout/EOF) while pause effect is still held.
        let paused = Rc::new(RefCell::new(false));
        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let paused_req = Rc::clone(&paused);
        let root_req = root.clone();
        let (sleep_err, sleep_writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(
                        &receipt_req,
                        "web",
                        true,
                        *paused_req.borrow(),
                    ));
                }
                if method == Method::POST && path == format!("/v1.53/containers/{web_id_req}/pause")
                {
                    let on_disk: Receipt =
                        provider_state::read(&root_req.join("state.json")).unwrap();
                    assert_eq!(on_disk.phase, SLEEP_INTENT);
                    assert!(on_disk.sleep_pending.contains(&web_id_req));
                    return Err(CandidateError::new(
                        "engine_transport",
                        "lost reply while pause is still queued",
                    ));
                }
                panic!("unexpected request {method} {path}");
            },
            |_, _, _| String::new(),
            || sleep(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(sleep_err.code, "engine_transport");
        assert_eq!(write_phases(&sleep_writes), vec![SLEEP_INTENT]);
        let on_disk: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(on_disk.phase, SLEEP_INTENT);
        assert!(on_disk.sleep_pending.contains(&web_id));

        // Step 2: While late pause is STILL pending (State.Paused == false, Running == true),
        // BOTH wake() and sleep() MUST keep sleep-intent uncertain and dispatch neither
        // pause nor unpause!
        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let (wake_err, wake_writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(&receipt_req, "web", true, false));
                }
                panic!("wake must not unpause or mutate while pause is unsettled: {method} {path}");
            },
            |_, _, _| String::new(),
            || wake(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(wake_err.code, "graph_wake_uncertain");
        assert!(wake_writes.is_empty());

        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let (sleep_retry_err, sleep_retry_writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(&receipt_req, "web", true, false));
                }
                panic!(
                    "sleep retry must not resend pause while pause is unsettled: {method} {path}"
                );
            },
            |_, _, _| String::new(),
            || sleep(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(sleep_retry_err.code, "graph_sleep_uncertain");
        assert!(sleep_retry_writes.is_empty());
        let still_pending: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(still_pending.phase, SLEEP_INTENT);
        assert!(still_pending.sleep_pending.contains(&web_id));

        // Step 3: Late pause takes effect (State.Paused = true). Next wake settles sleep_pending,
        // unpauses, and commits ready-observed cleanly.
        *paused.borrow_mut() = true;
        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let paused_req = Rc::clone(&paused);
        let (woken, wake_ok_writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(
                        &receipt_req,
                        "web",
                        true,
                        *paused_req.borrow(),
                    ));
                }
                if method == Method::POST
                    && path == format!("/v1.53/containers/{web_id_req}/unpause")
                {
                    *paused_req.borrow_mut() = false;
                    return Ok(Value::Null);
                }
                panic!("unexpected wake request {method} {path}");
            },
            |_, _, _| String::new(),
            || wake(candidate, test_run_id()).unwrap(),
        );
        assert_eq!(woken["phase"], "ready-observed");
        assert_eq!(woken["containers_unpaused"], 1);
        assert_eq!(
            write_phases(&wake_ok_writes),
            vec![SLEEP_INTENT, WAKE_INTENT, "ready-observed"]
        );
        let final_receipt: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert!(final_receipt.sleep_pending.is_empty());
        assert!(final_receipt.wake_pending.is_empty());

        // Step 4: Cross-boot thaw_for_cleanup clears sleep_pending even when State.Paused == false,
        // because the prior VM boot's dockerd is gone.
        let mut cross_receipt = still_pending;
        provider_state::write(&root.join("state.json"), &cross_receipt).unwrap();
        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let ((), _) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(&receipt_req, "web", false, false));
                }
                panic!("unexpected cross-boot thaw request {method} {path}");
            },
            |_, _, _| String::new(),
            || {
                let engine = Engine::connect_cleanup(candidate).unwrap();
                thaw_for_cleanup(&engine, &mut cross_receipt, &root, true, &|| Ok(())).unwrap();
            },
        );
        assert!(cross_receipt.sleep_pending.is_empty());
        assert!(cross_receipt.wake_pending.is_empty());
        assert_eq!(cross_receipt.phase, WAKE_INTENT);
    }

    #[test]
    fn unsettled_unpause_blocks_retry_and_subsequent_sleep_until_settled() {
        let provider = TestProvider::new("hack-wake-pending-fence");
        let candidate = &provider.candidate;
        let web_id = test_container_id('c');
        let (receipt, root) =
            make_receipt(&provider, SLEEPING, &[("web", &web_id, Condition::Started)]);

        // Step 1: First wake() arms wake_pending in wake-intent and sends POST /unpause A,
        // whose reply is lost while the container is still paused (simulating A held before lock).
        let unpause_dispatches = Rc::new(RefCell::new(0usize));
        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let root_req = root.clone();
        let unpause_count = Rc::clone(&unpause_dispatches);
        let (wake_err, wake_writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(&receipt_req, "web", true, true));
                }
                if method == Method::POST
                    && path == format!("/v1.53/containers/{web_id_req}/unpause")
                {
                    let on_disk: Receipt =
                        provider_state::read(&root_req.join("state.json")).unwrap();
                    assert_eq!(on_disk.phase, WAKE_INTENT);
                    assert!(on_disk.wake_pending.contains(&web_id_req));
                    *unpause_count.borrow_mut() += 1;
                    return Err(error(
                        "engine_transport",
                        "timed out while unpause A was still queued before container lock",
                    ));
                }
                panic!("unexpected wake #1 request {method} {path}");
            },
            |_, _, _| String::new(),
            || wake(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(wake_err.code, "engine_transport");
        assert_eq!(*unpause_dispatches.borrow(), 1);
        assert_eq!(write_phases(&wake_writes), vec![WAKE_INTENT]);
        let on_disk: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(on_disk.phase, WAKE_INTENT);
        assert!(on_disk.wake_pending.contains(&web_id));

        // Step 2: While unpause A is STILL held (State.Paused == true), BOTH retry wake()
        // and sleep() MUST refuse without dispatching a second POST /unpause B or committing sleeping.
        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let (retry_err, retry_writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(&receipt_req, "web", true, true));
                }
                panic!(
                    "retry wake must NOT dispatch a second unpause while A is unsettled: {method} {path}"
                );
            },
            |_, _, _| String::new(),
            || wake(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(retry_err.code, "graph_wake_uncertain");
        assert!(retry_writes.is_empty());
        assert_eq!(*unpause_dispatches.borrow(), 1);

        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let (sleep_err, sleep_writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(&receipt_req, "web", true, true));
                }
                panic!("sleep must NOT run while unpause A is still unsettled: {method} {path}");
            },
            |_, _, _| String::new(),
            || sleep(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(sleep_err.code, "graph_sleep_uncertain");
        assert!(sleep_writes.is_empty());

        // Step 3: Held unpause A completes (State.Paused becomes false). Retry wake() settles
        // wake_pending without sending any second POST /unpause, and commits ready-observed.
        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let (woken, wake_ok_writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(&receipt_req, "web", true, false));
                }
                panic!("settled wake should not resend unpause: {method} {path}");
            },
            |_, _, _| String::new(),
            || wake(candidate, test_run_id()).unwrap(),
        );
        assert_eq!(woken["phase"], "ready-observed");
        assert_eq!(woken["containers_unpaused"], 0);
        assert_eq!(
            write_phases(&wake_ok_writes),
            vec![WAKE_INTENT, "ready-observed"]
        );
        let after_wake: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert!(after_wake.wake_pending.is_empty());

        // Step 4: Subsequent sleep() succeeds cleanly with no delayed unpause left in flight.
        let paused = Rc::new(RefCell::new(false));
        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let paused_req = Rc::clone(&paused);
        let (slept, _) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(
                        &receipt_req,
                        "web",
                        true,
                        *paused_req.borrow(),
                    ));
                }
                if method == Method::POST && path == format!("/v1.53/containers/{web_id_req}/pause")
                {
                    *paused_req.borrow_mut() = true;
                    return Ok(Value::Null);
                }
                panic!("unexpected subsequent sleep request {method} {path}");
            },
            |_, _, _| String::new(),
            || sleep(candidate, test_run_id()).unwrap(),
        );
        assert_eq!(slept["phase"], SLEEPING);
        let final_receipt: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert!(final_receipt.sleep_pending.is_empty());
        assert!(final_receipt.wake_pending.is_empty());
    }

    #[test]
    fn pre_send_connect_failure_clears_pending_immediately_without_stranding() {
        let provider = TestProvider::new("hack-sleep-presend-clear");
        let candidate = &provider.candidate;
        let web_id = test_container_id('d');
        let (receipt, root) = make_receipt(
            &provider,
            "ready-observed",
            &[("web", &web_id, Condition::Started)],
        );

        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let (err, _) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(&receipt_req, "web", true, false));
                }
                if method == Method::POST && path == format!("/v1.53/containers/{web_id_req}/pause")
                {
                    return Err(error(
                        "engine_connect_refused",
                        "pre-send unix socket connect refused",
                    ));
                }
                panic!("unexpected pre-send sleep request {method} {path}");
            },
            |_, _, _| String::new(),
            || sleep(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(err.code, "engine_connect_refused");
        let after_refused: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(after_refused.phase, SLEEP_INTENT);
        assert!(
            after_refused.sleep_pending.is_empty(),
            "proven pre-send connect failure must clear sleep_pending immediately"
        );

        // Next sleep succeeds without stranding.
        let paused = Rc::new(RefCell::new(false));
        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let paused_req = Rc::clone(&paused);
        let (slept, _) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(
                        &receipt_req,
                        "web",
                        true,
                        *paused_req.borrow(),
                    ));
                }
                if method == Method::POST && path == format!("/v1.53/containers/{web_id_req}/pause")
                {
                    *paused_req.borrow_mut() = true;
                    return Ok(Value::Null);
                }
                panic!("unexpected retry sleep request {method} {path}");
            },
            |_, _, _| String::new(),
            || sleep(candidate, test_run_id()).unwrap(),
        );
        assert_eq!(slept["phase"], SLEEPING);

        // Same for wake pre-send connect failure: clears wake_pending immediately.
        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let (wake_err, _) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(&receipt_req, "web", true, true));
                }
                if method == Method::POST
                    && path == format!("/v1.53/containers/{web_id_req}/unpause")
                {
                    return Err(error(
                        "engine_connect_refused",
                        "pre-send unix socket connect refused",
                    ));
                }
                panic!("unexpected pre-send wake request {method} {path}");
            },
            |_, _, _| String::new(),
            || wake(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(wake_err.code, "engine_connect_refused");
        let after_wake_refused: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(after_wake_refused.phase, WAKE_INTENT);
        assert!(
            after_wake_refused.wake_pending.is_empty(),
            "proven pre-send connect failure must clear wake_pending immediately"
        );
    }

    #[test]
    fn crash_after_arming_sleep_pending_chunk_recovers_via_cleanup_without_pool_restart() {
        let provider = TestProvider::new("hack-sleep-crash-after-arm");
        let candidate = &provider.candidate;
        let web_id = test_container_id('e');
        let db_id = test_container_id('f');
        let (receipt, root) = make_receipt(
            &provider,
            "ready-observed",
            &[
                ("web", &web_id, Condition::Started),
                ("db", &db_id, Condition::Started),
            ],
        );

        // Step 1: Kill sender immediately after fsyncing the entire sleep_pending chunk,
        // BEFORE the first POST /pause is dispatched.
        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let db_id_req = db_id.clone();
        let (crash_err, _) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    return Ok(container_json(&receipt_req, "web", true, false));
                }
                if method == Method::GET && path == format!("/v1.53/containers/{db_id_req}/json") {
                    return Ok(container_json(&receipt_req, "db", true, false));
                }
                panic!("crash-after-arm must fire BEFORE any POST /pause: {method} {path}");
            },
            |_, _, _| String::new(),
            || {
                with_sleep_fault("sleep-after-arm", || {
                    sleep(candidate, test_run_id()).unwrap_err()
                })
            },
        );
        assert_eq!(crash_err.code, "graph_fault_injected");

        let stranded: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(stranded.phase, SLEEP_INTENT);
        assert!(stranded.sleep_pending.contains(&web_id));
        assert!(stranded.sleep_pending.contains(&db_id));

        // Step 2: Unpaused inspection alone cannot prove POST was never sent, so BOTH
        // sleep() and wake() refuse on the same boot.
        for op in ["sleep", "wake"] {
            let receipt_req = receipt.clone();
            let web_id_req = web_id.clone();
            let db_id_req = db_id.clone();
            let (err, writes) = with_provider(
                candidate,
                root.join("state.json"),
                move |method, path, _| {
                    if method == Method::GET && path == "/version" {
                        return Ok(version_reply());
                    }
                    if method == Method::GET
                        && path == format!("/v1.53/containers/{web_id_req}/json")
                    {
                        return Ok(container_json(&receipt_req, "web", true, false));
                    }
                    if method == Method::GET
                        && path == format!("/v1.53/containers/{db_id_req}/json")
                    {
                        return Ok(container_json(&receipt_req, "db", true, false));
                    }
                    panic!("{op} must refuse unsettled sleep_pending: {method} {path}");
                },
                |_, _, _| String::new(),
                || {
                    if op == "sleep" {
                        sleep(candidate, test_run_id()).unwrap_err()
                    } else {
                        wake(candidate, test_run_id()).unwrap_err()
                    }
                },
            );
            assert_eq!(
                err.code,
                if op == "sleep" {
                    "graph_sleep_uncertain"
                } else {
                    "graph_wake_uncertain"
                }
            );
            assert!(writes.is_empty());
        }

        // Step 3: Ordinary cleanup recovers the run on the SAME boot WITHOUT restarting the
        // shared pool, by committing cleanup-intent (locking out sleep/wake), stopping and
        // removing the immutable container IDs, proving absence, and clearing sleep_pending.
        // Also simulate a late pause landing on `db` right before its first stop attempt to
        // prove the bounded thaw-on-retry path settles World 2 as well!
        #[derive(Clone, Copy)]
        struct LiveState {
            present: bool,
            running: bool,
            paused: bool,
        }
        let containers = std::sync::Arc::new(std::sync::Mutex::new(BTreeMap::from([
            (
                web_id.clone(),
                LiveState {
                    present: true,
                    running: true,
                    paused: false,
                },
            ),
            (
                db_id.clone(),
                LiveState {
                    present: true,
                    running: true,
                    paused: false,
                },
            ),
        ])));
        let injected_late_pause = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let unpause_retry_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let db_id_req = db_id.clone();
        let root_req = root.clone();
        let containers_req = std::sync::Arc::clone(&containers);
        let late_pause_req = std::sync::Arc::clone(&injected_late_pause);
        let unpause_count_req = std::sync::Arc::clone(&unpause_retry_count);
        let cleaned = crate::provider::engine::fixture::with_concurrent_provider(
            candidate,
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                for (service, id) in [("web", &web_id_req), ("db", &db_id_req)] {
                    if method == Method::GET && path == format!("/v1.53/containers/{id}/json") {
                        let st = containers_req.lock().unwrap()[id];
                        if !st.present {
                            return Err(error("engine_not_found", "absent"));
                        }
                        return Ok(container_json(&receipt_req, service, st.running, st.paused));
                    }
                    if method == Method::POST && path == format!("/v1.53/containers/{id}/unpause") {
                        containers_req.lock().unwrap().get_mut(id).unwrap().paused = false;
                        unpause_count_req.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        return Ok(Value::Null);
                    }
                    if method == Method::POST
                        && path.starts_with(&format!("/v1.53/containers/{id}/stop"))
                    {
                        let on_disk: Receipt =
                            provider_state::read(&root_req.join("state.json")).unwrap();
                        assert_eq!(
                            on_disk.phase, "cleanup-intent",
                            "cleanup-intent must be durable before stopping containers with ambiguous sleep_pending"
                        );
                        assert!(
                            !on_disk.sleep_pending.is_empty(),
                            "sleep_pending must stay recorded until container removal is confirmed"
                        );
                        if service == "db"
                            && !late_pause_req.swap(true, std::sync::atomic::Ordering::SeqCst)
                        {
                            containers_req.lock().unwrap().get_mut(id).unwrap().paused = true;
                            return Err(error(
                                "engine_rejected",
                                "container is paused; unpause before stopping",
                            ));
                        }
                        let mut map = containers_req.lock().unwrap();
                        let st = map.get_mut(id).unwrap();
                        assert!(
                            !st.paused,
                            "stop must never target a still-paused container after retry thaw"
                        );
                        st.running = false;
                        return Ok(Value::Null);
                    }
                    if method == Method::DELETE
                        && (path == format!("/v1.53/containers/{id}")
                            || path == format!("/v1.53/containers/{id}?v=true"))
                    {
                        containers_req.lock().unwrap().get_mut(id).unwrap().present = false;
                        return Ok(Value::Null);
                    }
                }
                panic!("unexpected cleanup recovery request {method} {path}");
            },
            |script, _, _| {
                if script == STORAGE_BARRIER {
                    Ok(STORAGE_BARRIER_DONE.to_owned())
                } else {
                    Ok(String::new())
                }
            },
            || cleanup(candidate, test_run_id(), false).unwrap(),
        );
        assert_eq!(cleaned.phase, "stopped-data-retained");
        assert!(cleaned.sleep_pending.is_empty());
        assert!(cleaned.wake_pending.is_empty());
        assert_eq!(
            unpause_retry_count.load(std::sync::atomic::Ordering::SeqCst),
            1
        );

        // Peer graph admission is now unblocked on the same shared pool boot.
        let persisted: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(persisted.phase, "stopped-data-retained");
        assert!(persisted.sleep_pending.is_empty());
        assert!(persisted.wake_pending.is_empty());
    }

    #[test]
    fn graph_inspect_distinguishes_paused_from_running_services() {
        let provider = TestProvider::new("hack-sleep-inspect-paused");
        let candidate = &provider.candidate;
        let web_id = test_container_id('6');
        let db_id = test_container_id('7');
        let (receipt, root) = make_receipt(
            &provider,
            SLEEP_INTENT,
            &[
                ("web", &web_id, Condition::Started),
                ("db", &db_id, Condition::Started),
            ],
        );

        let receipt_req = receipt.clone();
        let web_id_req = web_id.clone();
        let db_id_req = db_id.clone();
        let (snapshot, _writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET && path == format!("/v1.53/containers/{web_id_req}/json") {
                    // Real Docker paused container reports Running == true AND Paused == true.
                    return Ok(container_json(&receipt_req, "web", true, true));
                }
                if method == Method::GET && path == format!("/v1.53/containers/{db_id_req}/json") {
                    return Ok(container_json(&receipt_req, "db", true, false));
                }
                panic!("unexpected inspect request {method} {path}");
            },
            |_, _, _| String::new(),
            || {
                let engine = Engine::connect(candidate).unwrap();
                inspect_using(candidate, &engine, test_run_id()).unwrap()
            },
        );

        assert_eq!(snapshot.receipt.phase, SLEEP_INTENT);
        assert_eq!(snapshot.observations["container:web"]["state"], "paused");
        assert_eq!(snapshot.observations["container:db"]["state"], "running");
        assert!(snapshot.port_endpoints.is_empty());
    }

    #[test]
    fn wake_with_expected_refuses_replaced_containers_without_unpausing_or_mutating_state() {
        let provider = TestProvider::new("hack-sleep-wake-expect-containers");
        let candidate = &provider.candidate;
        let old_id = test_container_id('1');
        let replacement_id = test_container_id('2');
        let (receipt, root) = make_receipt(
            &provider,
            SLEEPING,
            &[("web", &replacement_id, Condition::Started)],
        );
        let original_bytes = fs::read(root.join("state.json")).unwrap();
        let paused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let unpause_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));

        // Step 1: stale expected container ID must fail under the provider lease BEFORE
        // writing state.json or issuing any POST /unpause.
        let paused_refuse = std::sync::Arc::clone(&paused);
        let unpause_refuse = std::sync::Arc::clone(&unpause_calls);
        let (err, writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::POST && path.ends_with("/unpause") {
                    unpause_refuse.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    paused_refuse.store(false, std::sync::atomic::Ordering::SeqCst);
                }
                panic!("mismatched wake must not inspect or mutate engine: {method} {path}");
            },
            |_, _, _| String::new(),
            || {
                let mut expected_old = BTreeMap::new();
                expected_old.insert("web".to_owned(), old_id.clone());
                wake_with_expected(candidate, test_run_id(), Some(&expected_old)).unwrap_err()
            },
        );
        assert_eq!(err.code, "graph_wake_containers_changed");
        assert_eq!(unpause_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(
            paused.load(std::sync::atomic::Ordering::SeqCst),
            "replacement container must remain paused after refused wake"
        );
        assert!(writes.is_empty(), "refused wake must not mutate state.json");
        assert_eq!(fs::read(root.join("state.json")).unwrap(), original_bytes);

        // Step 2: matching expected container ID succeeds and unpauses the replacement.
        let receipt_ok = receipt.clone();
        let replacement_req = replacement_id.clone();
        let paused_ok = std::sync::Arc::clone(&paused);
        let unpause_ok = std::sync::Arc::clone(&unpause_calls);
        let (woke, _writes) = with_provider(
            candidate,
            root.join("state.json"),
            move |method, path, _| {
                if method == Method::GET && path == "/version" {
                    return Ok(version_reply());
                }
                if method == Method::GET
                    && path == format!("/v1.53/containers/{replacement_req}/json")
                {
                    return Ok(container_json(
                        &receipt_ok,
                        "web",
                        true,
                        paused_ok.load(std::sync::atomic::Ordering::SeqCst),
                    ));
                }
                if method == Method::POST
                    && path == format!("/v1.53/containers/{replacement_req}/unpause")
                {
                    unpause_ok.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    paused_ok.store(false, std::sync::atomic::Ordering::SeqCst);
                    return Ok(Value::Null);
                }
                panic!("unexpected wake request {method} {path}");
            },
            |_, _, _| String::new(),
            || {
                let mut expected_current = BTreeMap::new();
                expected_current.insert("web".to_owned(), replacement_id.clone());
                wake_with_expected(candidate, test_run_id(), Some(&expected_current)).unwrap()
            },
        );
        assert_eq!(woke["phase"], "ready-observed");
        assert_eq!(woke["containers_unpaused"], 1);
        assert_eq!(unpause_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(!paused.load(std::sync::atomic::Ordering::SeqCst));
    }
}
