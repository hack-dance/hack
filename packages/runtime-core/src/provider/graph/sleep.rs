//! Crash-recoverable project sleep (`cgroup` freeze) and wake (`cgroup` thaw).
//!
//! Three closed receipt phases bridge `ready-observed` and `sleeping`:
//! - `sleep-intent`: committed durably before any `POST /containers/{id}/pause`
//!   effect; re-running `sleep`, `wake`, or `cleanup` recovers deterministically
//!   by inspecting each owned container's actual `State.Paused` flag.
//! - `sleeping`: committed only after independent re-inspection proves every
//!   live owned container reports `State.Paused == true`.
//! - `wake-intent`: committed durably before any `POST /containers/{id}/unpause`
//!   effect; re-running `wake` or `cleanup` recovers deterministically without
//!   ever sending SIGTERM to a frozen cgroup.
//!
//! `graph::cleanup` enforces the thaw gate via [`thaw_for_cleanup`] before
//! writing `cleanup-intent` or invoking [`super::shutdown::stop_owned`].
use super::*;
use std::time::{Duration, Instant};

pub(super) const SLEEP_INTENT: &str = "sleep-intent";
pub(super) const SLEEPING: &str = "sleeping";
pub(super) const WAKE_INTENT: &str = "wake-intent";

/// Hard deadline for best-effort guest memory reclaim notification after a
/// durable transition into `sleeping`.
const SLEEP_MEMORY_RETURN_TRIGGER_BUDGET: Duration = Duration::from_millis(1500);

/// Best-effort trigger for the guest memory-return daemon after a run enters
/// `sleeping`. `OwnedGuest::execute_cleanup_until` already verifies `boot_id`,
/// `/storage/.hack-local-owner`, and `/storage` fstype before this runs.
const SLEEP_MEMORY_RETURN_TRIGGER_SCRIPT: &str = r#"
set -u
trigger_file=/run/hack-local/memory-return.trigger
marker_file=/run/hack-local/memory-return.started
(: > "$trigger_file") 2>/dev/null || true
if test -r "$marker_file" && read -r pid start rest < "$marker_file"; then
  case "$pid" in ''|*[!0-9]*|0|1) pid= ;; esac
  case "$start" in ''|*[!0-9]*|0) start= ;; esac
  if test -n "$pid" && test -n "$start" && test -r "/proc/$pid/stat" && read -r proc_stat < "/proc/$pid/stat"; then
    proc_stat=${proc_stat##*) }
    set -- $proc_stat
    if test "$#" -ge 20; then
      shift 19
      if test "$1" = "$start"; then
        kill -USR1 "$pid" 2>/dev/null || true
      fi
    fi
  fi
fi
printf 'memory-return-triggered-v1\n'
"#;

/// Whether a graph receipt phase belongs to the sleep/wake state machine.
pub(super) fn is_sleep_phase(phase: &str) -> bool {
    matches!(phase, SLEEP_INTENT | SLEEPING | WAKE_INTENT)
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
}

fn parse_pause_state(value: &Value, code: &'static str) -> Result<ContainerPauseState, CandidateError> {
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
    Ok(ContainerPauseState { paused, running })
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

fn dispatch_container_wave<'e>(
    engine: &Engine<'e>,
    ids: &[String],
    op: impl Fn(&Engine<'e>, &str) -> Result<(), CandidateError> + Sync,
) -> Result<(), CandidateError> {
    if ids.is_empty() {
        return Ok(());
    }
    for chunk in ids.chunks(execution::MAX_WAVE_CONCURRENCY) {
        if chunk.len() == 1 || engine.is_fixture_active() {
            for id in chunk {
                op(engine, id)?;
            }
            continue;
        }
        let op_ref = &op;
        let outcomes: Vec<Result<(), CandidateError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|id| scope.spawn(move || op_ref(engine, id)))
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle.join().unwrap_or_else(|_| {
                        Err(error(
                            "engine_protocol",
                            "Container pause/unpause worker panicked.",
                        ))
                    })
                })
                .collect()
        });
        for outcome in outcomes {
            outcome?;
        }
    }
    Ok(())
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

fn wake_service_summary(
    receipt: &Receipt,
    resource: &Resource,
    observed: &Value,
) -> Result<Value, CandidateError> {
    let obs = observation(observed)?;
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
        Observation::Restarting => ("restarting", None, None),
    };
    let readiness = receipt.readiness.get(&resource.key).copied().map(condition_str);
    Ok(json!({
        "service": resource.key,
        "container": resource.id,
        "state": state,
        "health": health,
        "readiness": readiness,
        "exit_code": exit_code,
    }))
}

fn trigger_guest_memory_return_best_effort(engine: &Engine<'_>) {
    let deadline = Instant::now() + SLEEP_MEMORY_RETURN_TRIGGER_BUDGET;
    let _ = engine
        .guest()
        .execute_cleanup_until(SLEEP_MEMORY_RETURN_TRIGGER_SCRIPT, &[], deadline);
}

#[cfg(not(test))]
struct DetachedMemoryReturn {
    agent_sock: PathBuf,
    boot_id: String,
    incarnation: String,
}

#[cfg(not(test))]
fn prepare_detached_memory_return(
    candidate: &Candidate,
    engine: &Engine<'_>,
) -> Option<DetachedMemoryReturn> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let incarnation = engine.guest().incarnation().to_owned();
    let boot_id = engine.guest().boot_id().to_owned();
    let owner = state::Owner::load(candidate).ok()?;
    if owner.token != incarnation {
        return None;
    }
    let real_sock = owner.real_data_dir(candidate).ok()?.join("agent.sock");
    let meta = fs::symlink_metadata(&real_sock).ok()?;
    // SAFETY: geteuid is a thread-safe scalar syscall with no preconditions.
    if !meta.file_type().is_socket() || meta.uid() != unsafe { libc::geteuid() } {
        return None;
    }
    Some(DetachedMemoryReturn {
        agent_sock: owner.data_dir().join("agent.sock"),
        boot_id,
        incarnation,
    })
}

#[cfg(not(test))]
fn spawn_detached_memory_return(target: DetachedMemoryReturn) {
    let _ = std::thread::Builder::new()
        .name("hack-sleep-reclaim".into())
        .spawn(move || {
            let script = format!(
                "set -eu\ntest \"$(cat /proc/sys/kernel/random/boot_id)\" = \"$1\"\ntest \"$(cat /storage/.hack-local-owner)\" = \"$2\"\ntest \"$(findmnt -n -o FSTYPE --mountpoint /storage)\" = ext4\nshift 2\n{SLEEP_MEMORY_RETURN_TRIGGER_SCRIPT}"
            );
            let deadline = Instant::now() + SLEEP_MEMORY_RETURN_TRIGGER_BUDGET;
            let _ = crate::provider::agent::exec_until(
                &target.agent_sock,
                &script,
                &[&target.boot_id, &target.incarnation],
                deadline,
            );
        });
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
/// receipt, independently prove `State.Paused == true` for each live container,
/// commit `sleeping`, and notify the guest memory-return daemon best-effort.
pub fn sleep(candidate: &Candidate, run: &str) -> Result<Value, CandidateError> {
    let started = Instant::now();
    let engine = Engine::connect(candidate)?;
    let (mut receipt, root) = load(candidate, &engine, run)?;
    require_mutable_sleep_receipt(&root, &receipt, "graph_sleep_refused")?;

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
        for ((resource, id), maybe_observed) in
            resources.into_iter().zip(ids).zip(observations)
        {
            let observed = maybe_observed.ok_or_else(|| {
                error(
                    "graph_sleep_uncertain",
                    format!(
                        "Owned container '{}' is absent before sleep.",
                        resource.key
                    ),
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

    // Durable intent BEFORE any engine pause effect.
    if receipt.phase != SLEEP_INTENT {
        receipt.set_phase(SLEEP_INTENT);
        state::write(&root.join("state.json"), &receipt)?;
    }

    dispatch_container_wave(&engine, &to_pause, Engine::pause_container)?;

    // Independent post-effect observation: never claim `sleeping` without proof.
    let mut paused_count = 0usize;
    {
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
    }

    receipt.set_phase(SLEEPING);
    state::write(&root.join("state.json"), &receipt)?;
    #[cfg(test)]
    {
        trigger_guest_memory_return_best_effort(&engine);
        drop(engine);
    }
    #[cfg(not(test))]
    {
        if engine.is_fixture_active()
            || std::env::var_os("HACK_NATIVE_SYNC_MEMORY_RETURN").is_some()
        {
            trigger_guest_memory_return_best_effort(&engine);
            drop(engine);
        } else {
            let detached = prepare_detached_memory_return(candidate, &engine);
            // Release the provider lease before triggering best-effort guest memory return
            // so an immediate `hack up` / `wake` / `ps` never hits `provider_busy`.
            drop(engine);
            if let Some(target) = detached {
                spawn_detached_memory_return(target);
            }
        }
    }

    Ok(json!({
        "run": run,
        "phase": SLEEPING,
        "containers_paused": paused_count,
        "already_sleeping": false,
        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }))
}

/// Thaw every paused owned container of `run` behind a durable `wake-intent`
/// receipt, independently prove `State.Paused == false` for every owned
/// container, and commit `ready-observed`.
pub fn wake(candidate: &Candidate, run: &str) -> Result<Value, CandidateError> {
    let started = Instant::now();
    let engine = Engine::connect(candidate)?;
    let (mut receipt, root) = load(candidate, &engine, run)?;
    require_mutable_sleep_receipt(&root, &receipt, "graph_wake_refused")?;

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
                let state = parse_pause_state(&observed, "graph_wake_uncertain")?;
                if state.paused {
                    return Err(error(
                        "graph_wake_uncertain",
                        format!(
                            "Ready graph container '{}' is unexpectedly paused.",
                            resource.key
                        ),
                    ));
                }
                services.push(wake_service_summary(&receipt, resource, &observed)?);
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
        for ((resource, id), maybe_observed) in
            resources.into_iter().zip(ids).zip(observations)
        {
            let observed = maybe_observed.ok_or_else(|| {
                error(
                    "graph_wake_uncertain",
                    format!(
                        "Owned container '{}' is absent before wake.",
                        resource.key
                    ),
                )
            })?;
            let state = parse_pause_state(&observed, "graph_wake_uncertain")?;
            if state.paused {
                to_unpause.push(id);
            }
        }
    }

    // Durable intent BEFORE any engine unpause effect.
    if receipt.phase != WAKE_INTENT {
        receipt.set_phase(WAKE_INTENT);
        state::write(&root.join("state.json"), &receipt)?;
    }

    let unpaused_count = to_unpause.len();
    dispatch_container_wave(&engine, &to_unpause, Engine::unpause_container)?;

    // Independent post-effect observation: never claim `ready-observed` while any container is paused.
    let mut services = Vec::new();
    {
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
            let state = parse_pause_state(&observed, "graph_wake_uncertain")?;
            if state.paused {
                return Err(error(
                    "graph_wake_uncertain",
                    format!(
                        "Owned container '{}' still reports State.Paused == true after unpause.",
                        resource.key
                    ),
                ));
            }
            services.push(wake_service_summary(&receipt, resource, &observed)?);
        }
    }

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

/// Thaw gate invoked by `cleanup_owned_fenced` whenever a receipt is in
/// `sleep-intent`, `sleeping`, or `wake-intent`.
///
/// Commits `wake-intent` durably and unpauses every paused present container
/// (then independently proves `State.Paused == false`) BEFORE `cleanup-intent`
/// is written or `shutdown::stop_owned` runs. Absent containers are skipped so
/// interrupted cleanups still settle cleanly.
pub(super) fn thaw_for_cleanup(
    engine: &Engine<'_>,
    receipt: &mut Receipt,
    root: &std::path::Path,
    fence: &impl Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    if !is_sleep_phase(&receipt.phase) {
        return Ok(());
    }
    fence()?;
    let mut to_unpause = Vec::new();
    {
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
    }

    if receipt.phase != WAKE_INTENT {
        fence()?;
        receipt.set_phase(WAKE_INTENT);
        state::write(&root.join("state.json"), receipt)?;
    }

    if !to_unpause.is_empty() {
        fence()?;
        dispatch_container_wave(engine, &to_unpause, Engine::unpause_container)?;
    }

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

    fn container_json(
        receipt: &Receipt,
        service: &str,
        running: bool,
        paused: bool,
    ) -> Value {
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
        let exec_scripts = Rc::new(RefCell::new(Vec::<String>::new()));

        let receipt_clone = receipt.clone();
        let states_req = Rc::clone(&states);
        let events_req = Rc::clone(&events);
        let root_req = root.clone();
        let exec_capture = Rc::clone(&exec_scripts);
        let root_exec = root.clone();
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
                    // Durable intent MUST already be committed on disk before any pause effect.
                    let on_disk: Receipt = provider_state::read(&root_req.join("state.json")).unwrap();
                    assert_eq!(on_disk.phase, SLEEP_INTENT);
                    let id = path
                        .strip_prefix("/v1.53/containers/")
                        .unwrap()
                        .strip_suffix("/pause")
                        .unwrap();
                    events_req.borrow_mut().push(format!("pause:{id}"));
                    states_req.borrow_mut().get_mut(id).unwrap().1 = true;
                    return Ok(Value::Null);
                }
                panic!("unexpected sleep request {method} {path}");
            },
            move |script, _, _| {
                // Memory return trigger MUST fire only after `sleeping` is committed on disk.
                let on_disk: Receipt = provider_state::read(&root_exec.join("state.json")).unwrap();
                assert_eq!(on_disk.phase, SLEEPING);
                exec_capture.borrow_mut().push(script.to_owned());
                "memory-return-triggered-v1\n".into()
            },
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
        assert_eq!(exec_scripts.borrow().len(), 1);
        assert!(exec_scripts.borrow()[0].contains("memory-return.trigger"));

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
            |_, _, _| panic!("idempotent sleep should not re-trigger memory return"),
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
                    let on_disk: Receipt = provider_state::read(&root_req.join("state.json")).unwrap();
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
        assert_eq!(write_phases(&wake_writes), vec![WAKE_INTENT, "ready-observed"]);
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
        assert_eq!(write_phases(&writes), vec![SLEEPING]);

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
        assert_eq!(write_phases(&wake_writes), vec!["ready-observed"]);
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
            |_, _, _| panic!("memory return must not fire when sleep proof fails"),
            || sleep(candidate, test_run_id()).unwrap_err(),
        );
        assert_eq!(err.code, "graph_sleep_uncertain");
        assert_eq!(write_phases(&writes), vec![SLEEP_INTENT]);
        let on_disk: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(on_disk.phase, SLEEP_INTENT);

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
        assert_eq!(write_phases(&wake_writes), vec![WAKE_INTENT]);
        let on_disk: Receipt = provider_state::read(&root.join("state.json")).unwrap();
        assert_eq!(on_disk.phase, WAKE_INTENT);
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
            let (_receipt, root) = make_receipt(
                &provider,
                phase,
                &[("web", &web_id, Condition::Started)],
            );
            let (err, writes) = with_provider(
                candidate,
                root.join("state.json"),
                move |method, path, _| {
                    if method == Method::GET && path == "/version" {
                        return Ok(version_reply());
                    }
                    panic!("disallowed sleep phase '{phase}' must refuse before engine calls: {method} {path}");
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
        let (receipt, root) = make_receipt(
            &provider,
            SLEEPING,
            &[("web", &web_id, Condition::Started)],
        );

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
                    let on_disk: Receipt = provider_state::read(&root_req.join("state.json")).unwrap();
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
                    let on_disk: Receipt = provider_state::read(&root_req.join("state.json")).unwrap();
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
        assert_eq!(*actions.borrow(), vec!["unpause", "delete"]);
        assert_eq!(
            write_phases(&writes),
            vec![WAKE_INTENT, "cleanup-intent", "stopped-data-retained"]
        );
    }

    #[test]
    fn graph_cleanup_refuses_before_cleanup_intent_if_thaw_cannot_prove_unpaused() {
        let provider = TestProvider::new("hack-sleep-cleanup-thaw-fail");
        let candidate = &provider.candidate;
        let web_id = test_container_id('f');
        let (receipt, root) = make_receipt(
            &provider,
            SLEEPING,
            &[("web", &web_id, Condition::Started)],
        );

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
        assert_eq!(write_phases(&writes), vec![WAKE_INTENT]);
    }
}
