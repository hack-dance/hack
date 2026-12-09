//! Value-free validation around the caller-owned, bounded Docker stop phase.
//!
//! The caller must independently verify graph ownership before preparing and
//! after stopping. These helpers never infer guest death from transport success,
//! delete resources, retry a stop, or convert a missing observation into success.
use super::{CandidateError, Engine, Kind, Receipt, Resource, error, hex, inspect_resource, state};
use crate::{
    error::{StopFailureDiagnostic, StopFailuresDiagnostic},
    provider::engine::{StopBatchFailure, StopTiming},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};

const RECEIPT_PENDING: &str = "shutdown-receipt.pending";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Prepared {
    pub(super) id: String,
    pub(super) grace_seconds: u32,
    pub(super) running: bool,
}

/// Terminal evidence is an observation, not proof of graceful application exit.
/// Nonzero exit and OOM are retained so the caller cannot report them as success.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Terminal {
    pub(super) id: String,
    pub(super) exit_code: u8,
    pub(super) oom_killed: bool,
    pub(super) stop_requested: bool,
    /// Observed stop wait in milliseconds when the container did not exit on
    /// its stop signal and reached the kill timeout (HACK-3251).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) kill_timeout_ms: Option<u64>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Evidence {
    version: u8,
    run: String,
    owner: String,
    plan: String,
    containers: BTreeMap<String, Terminal>,
}

/// Stop all preflighted containers in one bounded transport phase. The receipt
/// lacks dependency topology, so this does not promise reverse dependency order.
/// Persisted terminal records are descriptive only across retries; readers must
/// match immutable IDs. The returned map carries the live ownership-verified
/// container terminals observed during this lease-held stop phase so immediate
/// container removal can reuse those immutable IDs without re-inspecting before
/// `DELETE` (while still fencing and confirming post-`DELETE` absence).
pub(super) fn stop_owned(
    engine: &Engine<'_>,
    receipt: &mut Receipt,
    root: &Path,
    fence: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<BTreeMap<String, Terminal>, CandidateError> {
    let evidence = begin_stop(root, receipt)?;
    let observed = stop_selected(engine, receipt, true)?;
    publish_stop(root, receipt, evidence, observed.clone(), fence)?;
    Ok(observed)
}

/// Stop the exact selected containers. Scoped rollback retains its own
/// durable resource intent until it has verified removal.
pub(super) fn stop_selected(
    engine: &Engine<'_>,
    receipt: &Receipt,
    disarm: bool,
) -> Result<BTreeMap<String, Terminal>, CandidateError> {
    // Stop wins against engine restarts: disarm every admitted policy and
    // confirm it with a fresh observation before the first stop preflight. A
    // restart already pending in the engine is cancelled by the stop itself.
    let containers: Vec<&Resource> = receipt
        .resources
        .values()
        .filter(|r| r.kind == Kind::Container)
        .collect();
    let mut selected = Vec::new();
    let needs_prepare_inspect = if disarm {
        let (mut disarmed, any_disarmed) = disarm_and_inspect_owned(engine, receipt)?;
        if any_disarmed {
            true
        } else {
            for &resource in &containers {
                if let Some(value) = disarmed.remove(&resource.key) {
                    selected.push((resource, prepare(resource, &value)?));
                }
            }
            false
        }
    } else {
        true
    };
    if needs_prepare_inspect {
        let prepare_one = |resource: &Resource| -> Result<Option<Prepared>, CandidateError> {
            inspect_resource(engine, receipt, resource)?
                .map(|value| prepare(resource, &value))
                .transpose()
        };
        for chunk in containers.chunks(crate::project::execution::MAX_WAVE_CONCURRENCY) {
            let inspected: Vec<Result<Option<Prepared>, CandidateError>> = super::run_scoped_batch(
                "shutdown_prepare",
                chunk,
                |err| {
                    Err(error(
                        "graph_shutdown_refused",
                        format!("Shutdown pre-stop worker spawn failed: {err}"),
                    ))
                },
                || {
                    Err(error(
                        "graph_shutdown_refused",
                        "Shutdown pre-stop worker terminated unexpectedly.",
                    ))
                },
                |&resource| prepare_one(resource),
            );
            for (&resource, result) in chunk.iter().zip(inspected) {
                if let Some(prepared) = result? {
                    selected.push((resource, prepared));
                }
            }
        }
    }
    let stops = selected
        .iter()
        .filter(|(_, p)| p.running)
        .map(|(_, p)| (p.id.clone(), u64::from(p.grace_seconds)))
        .collect::<Vec<_>>();
    let timings = engine
        .stop_containers_timed(&stops)
        .map_err(|failure| {
            let admitted = selected
                .iter()
                .filter(|(_, prepared)| prepared.running)
                .map(|(resource, prepared)| (prepared.id.as_str(), resource.key.as_str()))
                .collect::<BTreeMap<_, _>>();
            stop_error(failure, &admitted)
        })?;
    // No container deletion is authorized until every selected instance has a
    // fresh matching terminal observation and that evidence is durable.
    let observe_terminal =
        |(resource, prepared): &(&Resource, Prepared)| -> Result<(String, Terminal), CandidateError> {
            let value = inspect_resource(engine, receipt, resource)?.ok_or_else(refused)?;
            let mut terminal = terminal(resource, &value, prepared.running)?;
            if terminal.id != prepared.id {
                return Err(refused());
            }
            terminal.kill_timeout_ms = detect_kill_timeout_ms(
                prepared.grace_seconds,
                terminal.exit_code,
                terminal.oom_killed,
                timings.get(&prepared.id).copied(),
            );
            Ok((format!("container:{}", resource.key), terminal))
        };
    let mut observed = BTreeMap::new();
    for chunk in selected.chunks(crate::project::execution::MAX_WAVE_CONCURRENCY) {
        let results: Vec<Result<(String, Terminal), CandidateError>> = super::run_scoped_batch(
            "shutdown_observe",
            chunk,
            |err| {
                Err(error(
                    "graph_shutdown_refused",
                    format!("Shutdown post-stop worker spawn failed: {err}"),
                ))
            },
            || {
                Err(error(
                    "graph_shutdown_refused",
                    "Shutdown post-stop worker terminated unexpectedly.",
                ))
            },
            |entry| observe_terminal(entry),
        );
        for result in results {
            let (key, terminal) = result?;
            observed.insert(key, terminal);
        }
    }
    Ok(observed)
}

fn begin_stop(root: &Path, receipt: &Receipt) -> Result<Evidence, CandidateError> {
    super::journal::retain_file(
        root,
        RECEIPT_PENDING,
        "shutdown-receipt-recovery",
        1024 * 1024,
    )?;
    super::journal::retain_file(root, "shutdown.pending", "shutdown-recovery", 64 * 1024)?;
    let path = root.join("shutdown.json");
    let evidence = if path.exists() || path.is_symlink() {
        state::read(&path)?
    } else {
        Evidence {
            version: 1,
            run: receipt.run.clone(),
            owner: receipt.owner.clone(),
            plan: receipt.plan_id.clone(),
            containers: BTreeMap::new(),
        }
    };
    validate_current(&evidence, receipt)?;
    Ok(evidence)
}

/// Publish the exact ID from fresh terminal inspection before shutdown evidence
/// and before any deletion. If interrupted, the next cleanup re-inspects using
/// the committed receipt. Pending bytes from either write are evidence only.
fn publish_stop(
    root: &Path,
    receipt: &mut Receipt,
    mut evidence: Evidence,
    observed: BTreeMap<String, Terminal>,
    fence: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    let mut changed = false;
    for (key, terminal) in observed {
        let resource = receipt.resources.get_mut(&key).ok_or_else(refused)?;
        match resource.id.as_deref() {
            Some(id) if id == terminal.id => {}
            None if receipt.phase == "cleanup-intent" && resource.has_unacknowledged_create() => {
                resource.id = Some(terminal.id.clone());
                resource.cleanup_observed_create = true;
                changed = true;
            }
            _ => return Err(refused()),
        }
        record(&mut evidence, key, terminal);
    }
    if changed {
        state::write_with_pending(
            &root.join("state.json"),
            &root.join(RECEIPT_PENDING),
            receipt,
            fence,
        )?;
        fence()?;
    }
    state::write_before_rename(&root.join("shutdown.json"), &evidence, fence)
}

fn validate(evidence: &Evidence, receipt: &Receipt) -> Result<(), CandidateError> {
    if evidence.version != 1
        || evidence.run != receipt.run
        || evidence.owner != receipt.owner
        || evidence.plan != receipt.plan_id
        || evidence.containers.len() > super::MAX_SERVICES
        || evidence
            .containers
            .iter()
            .any(|(key, value)| !hex(&value.id, 64) || !key.starts_with("container:"))
    {
        return Err(refused());
    }
    Ok(())
}

pub(super) fn validate_current(
    evidence: &Evidence,
    receipt: &Receipt,
) -> Result<(), CandidateError> {
    validate(evidence, receipt)?;
    if evidence.containers.keys().any(|key| {
        !receipt
            .resources
            .get(key)
            .is_some_and(|r| r.kind == Kind::Container)
    }) {
        return Err(refused());
    }
    Ok(())
}

/// Retain the last eight distinct observations before superseding current evidence.
/// Publication of history precedes replacement; either write can be retried after
/// interruption without losing the sole committed copy. History is diagnostic only.
fn replace(
    root: &Path,
    previous: &Evidence,
    next: &Evidence,
    receipt: &Receipt,
) -> Result<(), CandidateError> {
    let path = root.join("shutdown-history.json");
    let mut history: Vec<Evidence> = if path.exists() || path.is_symlink() {
        state::read_bounded(&path, 1024 * 1024)?
    } else {
        Vec::new()
    };
    if history.len() > 8 {
        return Err(refused());
    }
    for entry in &history {
        validate(entry, receipt)?;
    }
    if history.last() != Some(previous) {
        history.push(previous.clone());
    }
    if history.len() > 8 {
        history.remove(0);
    }
    super::journal::retain_file(
        root,
        "shutdown-history.pending",
        "shutdown-recovery",
        1024 * 1024,
    )?;
    state::write(&path, &history)?;
    super::journal::retain_file(root, "shutdown.pending", "shutdown-recovery", 64 * 1024)?;
    state::write(&root.join("shutdown.json"), next)
}

/// Called under the provider lease only after restore confirms all prior compute
/// absent and retains its stopped receipt. No previous stop claim crosses into
/// the freshly admitted generation, including when logical service keys survive.
pub(super) fn rebase_stopped(
    engine: &Engine<'_>,
    root: &Path,
    receipt: &Receipt,
) -> Result<(), CandidateError> {
    rebase_stopped_with(root, receipt, |old, resource| {
        Ok(inspect_resource(engine, old, resource)?.is_none())
    })
}

pub(super) fn rebase_stopped_with(
    root: &Path,
    receipt: &Receipt,
    absent: impl Fn(&Receipt, &Resource) -> Result<bool, CandidateError>,
) -> Result<(), CandidateError> {
    if receipt.phase != "stopped-data-retained"
        || receipt
            .resources
            .values()
            .any(|resource| resource.kind != Kind::Volume && resource.phase != "absent")
    {
        return Err(refused());
    }
    let path = root.join("shutdown.json");
    if !path.exists() && !path.is_symlink() {
        return Ok(());
    }
    let previous: Evidence = state::read(&path)?;
    validate(&previous, receipt)?;
    for (key, terminal) in &previous.containers {
        if !receipt.resources.get(key).is_some_and(|resource| {
            resource.kind == Kind::Container
                && resource.phase == "absent"
                && resource.id.as_deref() == Some(&terminal.id)
        }) {
            let old =
                super::restore_history::shutdown_generation(root, receipt, key, &terminal.id)?
                    .ok_or_else(refused)?;
            let resource = old.resources.get(key).ok_or_else(refused)?;
            if !absent(&old, resource)? {
                return Err(refused());
            }
        }
    }
    let next = Evidence {
        containers: BTreeMap::new(),
        ..previous.clone()
    };
    if previous != next {
        replace(root, &previous, &next, receipt)?;
    }
    Ok(())
}

/// Read-only selection or explicit repair of historical shutdown entries. This
/// never stops compute, changes a receipt, or acknowledges a foreground owner.
fn rebase_selection(
    engine: &Engine<'_>,
    root: &Path,
    receipt: &Receipt,
) -> Result<(String, Evidence, Evidence), CandidateError> {
    rebase_selection_with(root, receipt, |old, resource| {
        Ok(inspect_resource(engine, old, resource)?.is_none())
    })
}

fn rebase_selection_with(
    root: &Path,
    receipt: &Receipt,
    absent: impl Fn(&Receipt, &Resource) -> Result<bool, CandidateError>,
) -> Result<(String, Evidence, Evidence), CandidateError> {
    use sha2::{Digest, Sha256};
    if receipt.phase != "cleanup-intent"
        || root.join("state.pending").exists()
        || root.join("state.pending").is_symlink()
    {
        return Err(refused());
    }
    let previous: Evidence = state::read(&root.join("shutdown.json"))?;
    validate(&previous, receipt)?;
    let mut next = previous.clone();
    for (key, terminal) in &previous.containers {
        if receipt
            .resources
            .get(key)
            .is_some_and(|r| r.kind == Kind::Container && r.id.as_deref() == Some(&terminal.id))
        {
            continue;
        }
        let old = super::restore_history::shutdown_generation(root, receipt, key, &terminal.id)?
            .ok_or_else(refused)?;
        let resource = old.resources.get(key).ok_or_else(refused)?;
        // Inspect the immutable old ID, not its possibly reused name. A live,
        // terminal-but-present, foreign or unobservable ID all refuse repair.
        if !absent(&old, resource)? {
            return Err(refused());
        }
        next.containers.remove(key);
    }
    if next == previous || !next.containers.is_empty() {
        return Err(refused());
    }
    let bytes = serde_json::to_vec(&(receipt, &previous)).map_err(|_| refused())?;
    Ok((
        format!("{:x}", crate::Hex(Sha256::digest(bytes))),
        previous,
        next,
    ))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RebaseProof {
    version: u8,
    selection: String,
    receipt: String,
    evidence: String,
}
fn digest(value: &impl Serialize) -> Result<String, CandidateError> {
    use sha2::{Digest, Sha256};
    Ok(format!(
        "{:x}",
        crate::Hex(Sha256::digest(
            serde_json::to_vec(value).map_err(|_| refused())?
        ))
    ))
}

/// Exact receipt-bound evidence of an explicit repair. It admits only selection
/// into the separately fenced interrupted cleanup engine, never graph effects.
#[cfg(any(target_os = "macos", test))]
pub(super) fn repaired(root: &Path, receipt: &Receipt) -> Result<bool, CandidateError> {
    Ok(repaired_selection(root, receipt)?.is_some())
}
fn repaired_selection(root: &Path, receipt: &Receipt) -> Result<Option<String>, CandidateError> {
    repaired_selection_with(root, receipt, false)
}

// Inspection may select committed evidence despite an interrupted replacement;
// only the explicit repair may retain those pending bytes after selection matches.
fn repaired_selection_with(
    root: &Path,
    receipt: &Receipt,
    allow_pending: bool,
) -> Result<Option<String>, CandidateError> {
    let path = root.join("shutdown-rebase.json");
    if !path.exists() && !path.is_symlink() {
        return Ok(None);
    }
    for name in [
        "state.pending",
        "shutdown.pending",
        "shutdown-history.pending",
        "shutdown-rebase.pending",
    ] {
        if (name == "state.pending" || !allow_pending)
            && (root.join(name).exists() || root.join(name).is_symlink())
        {
            return Err(refused());
        }
    }
    let proof: RebaseProof = state::read(&path)?;
    if proof.version != 1
        || !hex(&proof.selection, 64)
        || !hex(&proof.receipt, 64)
        || !hex(&proof.evidence, 64)
    {
        return Err(refused());
    }
    if receipt.phase != "cleanup-intent" || proof.receipt != digest(receipt)? {
        return Ok(None);
    }
    let evidence: Evidence = state::read(&root.join("shutdown.json"))?;
    validate(&evidence, receipt)?;
    if proof.evidence != digest(&evidence)? || !evidence.containers.is_empty() {
        return Ok(None);
    }
    validate_current(&evidence, receipt)?;
    Ok(Some(proof.selection))
}

fn retain_rebase_pending(root: &Path) -> Result<(), CandidateError> {
    for (name, limit) in [
        ("shutdown.pending", 64 * 1024),
        ("shutdown-history.pending", 1024 * 1024),
        ("shutdown-rebase.pending", 64 * 1024),
    ] {
        super::journal::retain_file(root, name, "shutdown-recovery", limit)?;
    }
    Ok(())
}
fn pending_rebase(root: &Path) -> bool {
    [
        "shutdown.pending",
        "shutdown-history.pending",
        "shutdown-rebase.pending",
    ]
    .iter()
    .any(|name| root.join(name).exists() || root.join(name).is_symlink())
}

/// Inspect the stale evidence repair selection without modifying any files.
pub fn inspect_rebase(candidate: &super::Candidate, run: &str) -> Result<Value, CandidateError> {
    let engine = Engine::connect_cleanup(candidate)?;
    let (receipt, root) = super::load(candidate, &engine, run)?;
    if let Some(selection) = repaired_selection_with(&root, &receipt, true)? {
        return Ok(
            serde_json::json!({"run":run,"selection":selection,"repaired":true,
            "pending_evidence":pending_rebase(&root),"cleanup_required":true}),
        );
    }
    let (selection, previous, next) = rebase_selection(&engine, &root, &receipt)?;
    Ok(
        serde_json::json!({"run":run,"selection":selection,"pending_evidence":pending_rebase(&root),
        "retired_entries":previous.containers.len() - next.containers.len(),
        "current_entries":next.containers.len(),"repaired":false}),
    )
}

/// Explicitly replace only selected historical entries proven absent under the
/// provider lease. Normal cleanup/recovery must still stop all current containers.
pub fn recover_rebase(
    candidate: &super::Candidate,
    run: &str,
    expected: &str,
) -> Result<Value, CandidateError> {
    let engine = Engine::connect_cleanup(candidate)?;
    let (receipt, root) = super::load(candidate, &engine, run)?;
    if let Some(selection) = repaired_selection_with(&root, &receipt, true)? {
        if !hex(expected, 64) || selection != expected {
            return Err(refused());
        }
        retain_rebase_pending(&root)?;
        if repaired_selection(&root, &receipt)?.as_deref() != Some(selection.as_str()) {
            return Err(refused());
        }
        return Ok(
            serde_json::json!({"run":run,"selection":selection,"repaired":true,"cleanup_required":true}),
        );
    }
    let (selection, previous, next) = rebase_selection(&engine, &root, &receipt)?;
    if !hex(expected, 64) || selection != expected {
        return Err(refused());
    }
    retain_rebase_pending(&root)?;
    // Bind a narrowly admitted foreground recovery to this exact original receipt
    // and its empty replacement. Publish the proof first so a crash can retry.
    if !next.containers.is_empty() {
        return Err(refused());
    }
    super::journal::retain_file(
        &root,
        "shutdown-rebase.pending",
        "shutdown-recovery",
        64 * 1024,
    )?;
    state::write(
        &root.join("shutdown-rebase.json"),
        &RebaseProof {
            version: 1,
            selection: selection.clone(),
            receipt: digest(&receipt)?,
            evidence: digest(&next)?,
        },
    )?;
    replace(&root, &previous, &next, &receipt)?;
    Ok(serde_json::json!({"run":run,"selection":selection,"repaired":true,"cleanup_required":true}))
}

/// Disarm the engine restart policy of every owned container that still has one,
/// returning each present container's fresh verified inspect value keyed by service
/// along with whether any container required a restart-policy update.
/// Each target is ownership-verified by inspection before and after the update.
/// Idempotent: an already disarmed or absent container needs no effect.
fn disarm_and_inspect_owned(
    engine: &Engine<'_>,
    receipt: &Receipt,
) -> Result<(BTreeMap<String, Value>, bool), CandidateError> {
    let containers: Vec<&Resource> = receipt
        .resources
        .values()
        .filter(|r| r.kind == Kind::Container)
        .collect();
    let mut inspected = BTreeMap::new();
    let mut any_disarmed = false;
    for chunk in containers.chunks(crate::project::execution::MAX_WAVE_CONCURRENCY) {
        let results: Vec<Result<Option<(Value, bool)>, CandidateError>> = super::run_scoped_batch(
            "shutdown_disarm",
            chunk,
            |err| {
                Err(error(
                    "graph_shutdown_refused",
                    format!("Shutdown disarm worker spawn failed: {err}"),
                ))
            },
            || {
                Err(error(
                    "graph_shutdown_refused",
                    "Shutdown disarm worker terminated unexpectedly.",
                ))
            },
            |&resource| disarm_and_inspect_one(engine, receipt, resource),
        );
        for (&resource, result) in chunk.iter().zip(results) {
            if let Some((value, disarmed)) = result? {
                any_disarmed |= disarmed;
                inspected.insert(resource.key.clone(), value);
            }
        }
    }
    Ok((inspected, any_disarmed))
}

/// Disarm the engine restart policy of every owned container that still has one.
/// Each target is ownership-verified by inspection before and after the update.
/// Idempotent: an already disarmed or absent container needs no effect.
#[cfg(target_os = "macos")]
pub(super) fn disarm_owned(engine: &Engine<'_>, receipt: &Receipt) -> Result<(), CandidateError> {
    disarm_and_inspect_owned(engine, receipt).map(|_| ())
}

fn disarm_and_inspect_with(
    resource: &Resource,
    mut inspect: impl FnMut() -> Result<Option<Value>, CandidateError>,
    disarm: impl FnOnce(&str) -> Result<(), CandidateError>,
) -> Result<Option<(Value, bool)>, CandidateError> {
    let Some(value) = inspect()? else {
        return Ok(None);
    };
    let Some(id) = super::restart_policy::disarm_target(resource, &value)? else {
        return Ok(Some((value, false)));
    };
    disarm(&id)?;
    let value = inspect()?.ok_or_else(refused)?;
    if value["Id"].as_str() != Some(id.as_str()) {
        return Err(refused());
    }
    super::restart_policy::verify_disarmed(&value)?;
    Ok(Some((value, true)))
}

/// Disarm one owned container and return its fresh verified inspect value if present,
/// plus whether a restart-policy update was issued.
/// The receipt-admitted policy is the authority; an engine policy the receipt never
/// admitted refuses without any effect. Containers already inspected with `"no"` / `""`
/// skip `POST /containers/{id}/update` and the second `GET`.
fn disarm_and_inspect_one(
    engine: &Engine<'_>,
    receipt: &Receipt,
    resource: &Resource,
) -> Result<Option<(Value, bool)>, CandidateError> {
    disarm_and_inspect_with(
        resource,
        || inspect_resource(engine, receipt, resource),
        |id| engine.disarm_restart_policy(id),
    )
}

/// Disarm one owned container. The receipt-admitted policy is the authority;
/// an engine policy the receipt never admitted refuses without any effect.
#[cfg(target_os = "macos")]
pub(super) fn disarm_one(
    engine: &Engine<'_>,
    receipt: &Receipt,
    resource: &Resource,
) -> Result<(), CandidateError> {
    disarm_and_inspect_one(engine, receipt, resource).map(|_| ())
}

pub(super) fn stop_error(
    failure: StopBatchFailure,
    admitted: &BTreeMap<&str, &str>,
) -> CandidateError {
    let StopBatchFailure { error, failures } = failure;
    if failures.is_empty() {
        return error;
    }
    let detail = failures
        .into_iter()
        .map(|failure| {
            admitted
                .get(failure.id.as_str())
                .map(|service| StopFailureDiagnostic {
                    service: (*service).to_owned(),
                    stage: failure.stage,
                })
        })
        .collect::<Option<Vec<_>>>();
    match detail {
        Some(failures) => error.with_stop_failures(StopFailuresDiagnostic {
            version: 1,
            failures,
        }),
        None => error,
    }
}

// Preserve a committed stop observation across cleanup retries, but never carry
// that claim into a different immutable container generation.
fn record(evidence: &mut Evidence, key: String, observed: Terminal) {
    record_terminal(&mut evidence.containers, key, observed);
}
/// Retain an observed stop request and kill-timeout wait across retries of the
/// same immutable container generation.
pub(super) fn record_terminal(
    containers: &mut BTreeMap<String, Terminal>,
    key: String,
    mut observed: Terminal,
) {
    if let Some(previous) = containers.get(&key) {
        if previous.id == observed.id {
            observed.stop_requested |= previous.stop_requested;
            if observed.kill_timeout_ms.is_none() {
                observed.kill_timeout_ms = previous.kill_timeout_ms;
            }
        }
    }
    containers.insert(key, observed);
}

/// Classify a container stop as reaching the kill timeout when the engine
/// executed the stop (HTTP 204, not 304), the container exited with SIGKILL
/// (137) without OOM, and the observed wait reached the configured grace
/// period (allowing 500 ms of timer granularity slack).
pub(super) fn detect_kill_timeout_ms(
    grace_seconds: u32,
    exit_code: u8,
    oom_killed: bool,
    timing: Option<StopTiming>,
) -> Option<u64> {
    let timing = timing?;
    if grace_seconds == 0 || !timing.stopped_by_request || exit_code != 137 || oom_killed {
        return None;
    }
    let grace_ms = u64::from(grace_seconds).saturating_mul(1000);
    let threshold_ms = grace_ms.saturating_sub(500);
    if timing.wait_ms >= threshold_ms {
        Some(timing.wait_ms)
    } else {
        None
    }
}

#[cfg(test)]
mod native_test;
#[cfg(test)]
mod rebase_tests;

fn refused() -> CandidateError {
    error(
        "graph_shutdown_uncertain",
        "Container shutdown identity, state or bounded stop policy is uncertain.",
    )
}

fn signal_valid(value: &Value) -> bool {
    let Some(signal) = value.as_str() else {
        return value.is_null();
    };
    // Absent/empty means Docker's default SIGTERM; an image can specify a signal.
    if signal.is_empty() {
        return true;
    }
    if let Ok(number) = signal.parse::<u8>() {
        return (1..=64).contains(&number) && number.to_string() == signal;
    }
    let name = signal.strip_prefix("SIG").unwrap_or(signal);
    matches!(
        name,
        "HUP"
            | "INT"
            | "QUIT"
            | "ILL"
            | "TRAP"
            | "ABRT"
            | "IOT"
            | "BUS"
            | "FPE"
            | "KILL"
            | "USR1"
            | "SEGV"
            | "USR2"
            | "PIPE"
            | "ALRM"
            | "TERM"
            | "STKFLT"
            | "CHLD"
            | "CLD"
            | "CONT"
            | "STOP"
            | "TSTP"
            | "TTIN"
            | "TTOU"
            | "URG"
            | "XCPU"
            | "XFSZ"
            | "VTALRM"
            | "PROF"
            | "WINCH"
            | "IO"
            | "POLL"
            | "PWR"
            | "SYS"
            | "UNUSED"
    )
}

/// Parse an ownership-verified observation before any stop requests are issued.
/// All selected containers should pass this preflight before the first effect.
/// A missing journal ID is recoverable only after the caller verifies the observed
/// labels/name/image; retain the returned ID across the effect and reinspection.
pub(super) fn prepare(resource: &Resource, inspected: &Value) -> Result<Prepared, CandidateError> {
    let id = inspected["Id"]
        .as_str()
        .filter(|id| hex(id, 64))
        .ok_or_else(refused)?;
    if resource.kind != Kind::Container
        || resource
            .id
            .as_deref()
            .is_some_and(|recorded| recorded != id)
    {
        return Err(refused());
    }
    let grace_seconds = inspected["Config"]["StopTimeout"]
        .as_u64()
        .filter(|value| *value <= 30)
        .ok_or_else(refused)? as u32;
    if !signal_valid(&inspected["Config"]["StopSignal"]) {
        return Err(refused());
    }
    let state = &inspected["State"];
    // The engine reports a pending policy restart as running with no process.
    // Only a receipt-admitted policy makes that a stoppable state; the stop
    // cancels the pending restart and a fresh terminal observation must follow.
    let restarting = state["Restarting"].as_bool() == Some(true)
        && super::restart_policy::admits_restarting(resource)
        && state["Running"] == true
        && state["Status"] == "restarting"
        && state["Pid"] == 0;
    // The engine marks a container dead when it begins removing it, and leaves it dead
    // when that removal fails (for example when its writable layer cannot be deleted).
    // A dead container has no process and can never run again: it is terminal, and only
    // a further removal applies to it.
    let dead = state["Dead"].as_bool() == Some(true)
        && state["Running"] == false
        && state["Status"] == "dead"
        && state["Pid"] == 0;
    if state["Paused"].as_bool() != Some(false)
        || (state["Restarting"].as_bool() != Some(false) && !restarting)
        || (state["Dead"].as_bool() != Some(false) && !dead)
        || state["OOMKilled"].as_bool().is_none()
        || state["ExitCode"]
            .as_u64()
            .filter(|code| *code <= 255)
            .is_none()
    {
        return Err(refused());
    }
    let running = state["Running"].as_bool().ok_or_else(refused)?;
    let pid = state["Pid"]
        .as_u64()
        .filter(|pid| *pid <= i32::MAX as u64)
        .ok_or_else(refused)?;
    match (running, state["Status"].as_str(), pid) {
        (true, Some("running"), 1..) => {}
        (true, Some("restarting"), 0) if restarting => {}
        (false, Some("exited"), 0) => {}
        (false, Some("dead"), 0) if dead => {}
        // Docker may assign a nonzero exit code when startup fails before the
        // container ever runs. Preserve that failure without requesting a stop.
        (false, Some("created"), 0) if state["OOMKilled"] == false => {}
        _ => return Err(refused()),
    }
    Ok(Prepared {
        id: id.into(),
        grace_seconds,
        running,
    })
}

/// Require a fresh ownership-verified terminal observation after the stop phase.
/// `stop_requested` is supplied from this operation, never inferred from exit code.
/// The caller must also compare the returned ID to its retained `Prepared.id`,
/// including when a pre-create journal did not yet contain the resource ID.
pub(super) fn terminal(
    resource: &Resource,
    inspected: &Value,
    stop_requested: bool,
) -> Result<Terminal, CandidateError> {
    let prepared = prepare(resource, inspected)?;
    if prepared.running || (stop_requested && inspected["State"]["Status"] == "created") {
        return Err(refused());
    }
    Ok(Terminal {
        id: prepared.id,
        exit_code: inspected["State"]["ExitCode"]
            .as_u64()
            .ok_or_else(refused)? as u8,
        oom_killed: inspected["State"]["OOMKilled"]
            .as_bool()
            .ok_or_else(refused)?,
        stop_requested,
        kill_timeout_ms: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{error::StopFailureStage, provider::engine::StopFailure};
    use serde_json::json;

    #[test]
    fn detect_kill_timeout_requires_engine_stop_sigkill_non_oom_and_grace_wait() {
        assert_eq!(
            detect_kill_timeout_ms(
                10,
                137,
                false,
                Some(StopTiming {
                    stopped_by_request: true,
                    wait_ms: 10_042,
                }),
            ),
            Some(10_042)
        );
        assert_eq!(
            detect_kill_timeout_ms(
                10,
                137,
                false,
                Some(StopTiming {
                    stopped_by_request: true,
                    wait_ms: 9_650,
                }),
            ),
            Some(9_650)
        );
        assert_eq!(
            detect_kill_timeout_ms(
                10,
                137,
                false,
                Some(StopTiming {
                    stopped_by_request: true,
                    wait_ms: 250,
                }),
            ),
            None
        );
        assert_eq!(
            detect_kill_timeout_ms(
                10,
                137,
                true,
                Some(StopTiming {
                    stopped_by_request: true,
                    wait_ms: 10_100,
                }),
            ),
            None
        );
        assert_eq!(
            detect_kill_timeout_ms(
                10,
                137,
                false,
                Some(StopTiming {
                    stopped_by_request: false,
                    wait_ms: 10_100,
                }),
            ),
            None
        );
        assert_eq!(
            detect_kill_timeout_ms(
                10,
                0,
                false,
                Some(StopTiming {
                    stopped_by_request: true,
                    wait_ms: 10_100,
                }),
            ),
            None
        );
        assert_eq!(
            detect_kill_timeout_ms(
                10,
                143,
                false,
                Some(StopTiming {
                    stopped_by_request: true,
                    wait_ms: 10_100,
                }),
            ),
            None
        );
        assert_eq!(
            detect_kill_timeout_ms(
                0,
                137,
                false,
                Some(StopTiming {
                    stopped_by_request: true,
                    wait_ms: 15,
                }),
            ),
            None
        );
    }

    #[test]
    fn terminal_omits_kill_timeout_ms_when_none_and_reads_legacy_records() {
        let plain = Terminal {
            id: "a".repeat(64),
            exit_code: 0,
            oom_killed: false,
            stop_requested: true,
            kill_timeout_ms: None,
        };
        let encoded = serde_json::to_string(&plain).unwrap();
        assert!(!encoded.contains("kill_timeout_ms"));
        let decoded: Terminal = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, plain);

        let timed_out = Terminal {
            kill_timeout_ms: Some(10_042),
            ..plain
        };
        let encoded_timed_out = serde_json::to_string(&timed_out).unwrap();
        assert!(encoded_timed_out.contains("\"kill_timeout_ms\":10042"));
        let decoded_timed_out: Terminal = serde_json::from_str(&encoded_timed_out).unwrap();
        assert_eq!(decoded_timed_out, timed_out);
    }

    #[test]
    fn stop_detail_uses_only_admitted_service_names_and_omits_foreign_ids() {
        let id = "a".repeat(64);
        let secret_id = "b".repeat(64);
        let error = stop_error(
            StopBatchFailure {
                error: CandidateError::new("engine_protocol", "Value-free stop refusal."),
                failures: vec![StopFailure {
                    id: id.clone(),
                    stage: StopFailureStage::Timeout,
                }]
                .into(),
            },
            &BTreeMap::from([(id.as_str(), "web")]),
        );
        let encoded = serde_json::to_string(&error).unwrap();
        assert!(encoded.contains("\"service\":\"web\""));
        assert!(encoded.contains("\"stage\":\"timeout\""));
        assert!(!encoded.contains(&id));
        let foreign = stop_error(
            StopBatchFailure {
                error: CandidateError::new("engine_protocol", "Value-free stop refusal."),
                failures: vec![StopFailure {
                    id: secret_id.clone(),
                    stage: StopFailureStage::Timeout,
                }]
                .into(),
            },
            &BTreeMap::from([(id.as_str(), "web")]),
        );
        let encoded = serde_json::to_string(&foreign).unwrap();
        assert!(!encoded.contains("stop_failures"));
        assert!(!encoded.contains(&secret_id));
    }

    #[test]
    fn interrupted_evidence_is_retained_and_retry_preserves_only_matching_stop_identity() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let fixture = super::super::tests::Fixture::new();
        let path = fixture.0.join("shutdown.json");
        let mut evidence = Evidence {
            version: 1,
            run: "run".into(),
            owner: "owner".into(),
            plan: "plan".into(),
            containers: BTreeMap::new(),
        };
        let observed = Terminal {
            id: "a".repeat(64),
            exit_code: 0,
            oom_killed: false,
            stop_requested: true,
            kill_timeout_ms: None,
        };
        record(&mut evidence, "container:service".into(), observed.clone());
        state::write(&path, &evidence).unwrap();
        // A committed observation survives a crash before deletion and an
        // interrupted replacement. Pending bytes are retained, never decoded.
        let pending = fixture.0.join("shutdown.pending");
        fs::write(&pending, b"{torn").unwrap();
        fs::set_permissions(&pending, fs::Permissions::from_mode(0o600)).unwrap();
        let retained = super::super::journal::retain_file(
            &fixture.0,
            "shutdown.pending",
            "shutdown-recovery",
            64 * 1024,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            fs::read(retained.join("interrupted.pending")).unwrap(),
            b"{torn"
        );
        let mut recovered: Evidence = state::read(&path).unwrap();
        let mut fresh = observed;
        fresh.stop_requested = false;
        fresh.exit_code = 137;
        fresh.oom_killed = true;
        record(&mut recovered, "container:service".into(), fresh.clone());
        state::write(&path, &recovered).unwrap();
        let committed: Evidence = state::read(&path).unwrap();
        let terminal = &committed.containers["container:service"];
        assert!(terminal.stop_requested);
        assert_eq!(terminal.exit_code, 137);
        assert!(terminal.oom_killed);
        fresh.id = "b".repeat(64);
        record(&mut recovered, "container:service".into(), fresh);
        assert!(!recovered.containers["container:service"].stop_requested);
        assert_eq!(recovered.containers.len(), 1);
    }

    pub(super) fn fixture() -> (Resource, Value) {
        let resource = Resource {
            loopback_ports: Vec::new(),
            routing: None,
            networks: None,
            outbound: false,
            cache: None,
            cache_provenance: None,
            disposable_caches: Vec::new(),
            restart_policy: None,
            kind: Kind::Container,
            key: "service".into(),
            name: "owned-service".into(),
            id: Some("a".repeat(64)),
            cleanup_observed_create: false,
            image: Some(format!("sha256:{}", "b".repeat(64))),
            phase: "started".into(),
            amd64_emulation: None,
        };
        let value = json!({"Id":resource.id,"Config":{"StopTimeout":10,"StopSignal":"SIGTERM"},
            "State":{"Running":true,"Status":"running","Pid":42,"Paused":false,
            "Restarting":false,"Dead":false,"OOMKilled":false,"ExitCode":0}});
        (resource, value)
    }

    #[test]
    fn validates_policy_boundaries_and_exact_immutable_identity() {
        let (mut resource, mut value) = fixture();
        for grace in [0, 30] {
            value["Config"]["StopTimeout"] = json!(grace);
            assert_eq!(prepare(&resource, &value).unwrap().grace_seconds, grace);
        }
        for invalid in [json!(-1), json!(31), json!(null), json!("10"), json!(1.5)] {
            value["Config"]["StopTimeout"] = invalid;
            assert!(prepare(&resource, &value).is_err());
        }
        value["Config"]["StopTimeout"] = json!(10);
        value["Id"] = json!("c".repeat(64));
        assert!(prepare(&resource, &value).is_err());
        value["Id"] = json!("a".repeat(64));
        resource.id = None;
        assert_eq!(prepare(&resource, &value).unwrap().id, "a".repeat(64));
        value["Id"] = json!("invalid");
        assert!(prepare(&resource, &value).is_err());
    }

    #[test]
    fn refuses_uncertain_or_contradictory_process_state() {
        let (resource, value) = fixture();
        for (field, invalid) in [
            ("Paused", json!(true)),
            ("Restarting", json!(true)),
            ("Dead", json!(true)),
            ("Pid", json!(0)),
            ("Pid", json!(-1)),
            ("Status", json!("exited")),
            ("Running", json!(null)),
            ("OOMKilled", json!(null)),
            ("ExitCode", json!(256)),
        ] {
            let mut changed = value.clone();
            changed["State"][field] = invalid;
            assert!(prepare(&resource, &changed).is_err(), "{field}");
        }
        assert!(terminal(&resource, &value, true).is_err());
    }

    /// HACK-1968: a failed layer removal leaves the engine reporting the container dead.
    fn dead(value: &mut Value) {
        value["State"]["Running"] = json!(false);
        value["State"]["Status"] = json!("dead");
        value["State"]["Pid"] = json!(0);
        value["State"]["Dead"] = json!(true);
        value["State"]["ExitCode"] = json!(1);
    }

    #[test]
    fn a_dead_container_is_terminal_with_its_exit_evidence() {
        let (resource, mut value) = fixture();
        dead(&mut value);
        let prepared = prepare(&resource, &value).unwrap();
        assert!(!prepared.running, "a dead container is never a stop target");
        for stop_requested in [false, true] {
            let evidence = terminal(&resource, &value, stop_requested).unwrap();
            assert_eq!(evidence.exit_code, 1);
            assert_eq!(evidence.stop_requested, stop_requested);
        }
        // Dead with any sign of a process, or an inconsistent status, stays uncertain.
        for (field, invalid) in [
            ("Running", json!(true)),
            ("Pid", json!(42)),
            ("Status", json!("running")),
            ("Status", json!("removing")),
            ("Paused", json!(true)),
            ("Dead", json!(null)),
        ] {
            let mut changed = value.clone();
            changed["State"][field] = invalid;
            assert!(prepare(&resource, &changed).is_err(), "{field}");
        }
    }

    fn restarting(value: &mut Value) {
        value["State"]["Restarting"] = json!(true);
        value["State"]["Status"] = json!("restarting");
        value["State"]["Pid"] = json!(0);
        value["State"]["ExitCode"] = json!(137);
        // The engine keeps the previous incarnation's exit facts while waiting.
        value["State"]["OOMKilled"] = json!(true);
    }

    #[test]
    fn admitted_restart_policy_makes_pending_restart_a_stop_target() {
        let (mut resource, mut value) = fixture();
        restarting(&mut value);
        // Without receipt admission a restarting container stays uncertain.
        assert!(prepare(&resource, &value).is_err());
        resource.restart_policy = Some(super::super::restart_policy::RestartPolicy::UnlessStopped);
        let prepared = prepare(&resource, &value).unwrap();
        assert!(prepared.running);
        assert_eq!(prepared.grace_seconds, 10);
        // A stop cannot be confirmed while the engine still reports a pending restart.
        assert!(terminal(&resource, &value, true).is_err());
        for (field, invalid) in [
            ("Running", json!(false)),
            ("Status", json!("running")),
            ("Pid", json!(42)),
            ("Paused", json!(true)),
            ("Dead", json!(true)),
        ] {
            let mut changed = value.clone();
            changed["State"][field] = invalid;
            assert!(prepare(&resource, &changed).is_err(), "{field}");
        }
        // After the stop wins, the ordinary terminal proof applies unchanged.
        value["State"]["Restarting"] = json!(false);
        value["State"]["Running"] = json!(false);
        value["State"]["Status"] = json!("exited");
        let evidence = terminal(&resource, &value, true).unwrap();
        assert_eq!(evidence.exit_code, 137);
        assert!(evidence.stop_requested);
    }

    #[test]
    fn retains_exit_and_oom_evidence_without_claiming_graceful_exit() {
        let (resource, mut value) = fixture();
        value["State"]["Running"] = json!(false);
        value["State"]["Status"] = json!("exited");
        value["State"]["Pid"] = json!(0);
        value["State"]["ExitCode"] = json!(137);
        value["State"]["OOMKilled"] = json!(true);
        let evidence = terminal(&resource, &value, true).unwrap();
        assert_eq!(evidence.exit_code, 137);
        assert!(evidence.oom_killed && evidence.stop_requested);
        assert!(!terminal(&resource, &value, false).unwrap().stop_requested);
    }

    #[test]
    fn created_is_terminal_only_without_a_claimed_stop() {
        let (resource, mut value) = fixture();
        value["State"]["Running"] = json!(false);
        value["State"]["Status"] = json!("created");
        value["State"]["Pid"] = json!(0);
        for code in [0, 126, 127, 128, 255] {
            value["State"]["ExitCode"] = json!(code);
            assert!(!prepare(&resource, &value).unwrap().running);
            let evidence = terminal(&resource, &value, false).unwrap();
            assert_eq!(evidence.exit_code, code);
            assert!(!evidence.stop_requested && !evidence.oom_killed);
            assert!(terminal(&resource, &value, true).is_err());
        }
        value["State"]["Pid"] = json!(42);
        assert!(terminal(&resource, &value, false).is_err());
    }

    #[test]
    fn created_start_failure_does_not_strand_running_siblings_or_lose_failure_evidence() {
        let (resource, mut value) = fixture();
        value["State"]["Running"] = json!(false);
        value["State"]["Status"] = json!("created");
        value["State"]["Pid"] = json!(0);
        value["State"]["ExitCode"] = json!(128);
        value["State"]["Error"] = json!("synthetic private startup details");
        let failed = prepare(&resource, &value).unwrap();
        let mut selected = vec![failed.clone()];
        for index in 1..=9 {
            let (mut sibling, mut observed) = fixture();
            sibling.id = Some(format!("{index:064x}"));
            observed["Id"] = json!(sibling.id);
            selected.push(prepare(&sibling, &observed).unwrap());
        }
        let stop_ids = selected
            .iter()
            .filter(|prepared| prepared.running)
            .map(|prepared| &prepared.id)
            .collect::<Vec<_>>();
        assert_eq!(stop_ids.len(), 9);
        assert!(!stop_ids.contains(&&failed.id));
        let evidence = terminal(&resource, &value, failed.running).unwrap();
        assert_eq!(evidence.exit_code, 128);
        assert!(!evidence.stop_requested && !evidence.oom_killed);
        let encoded = serde_json::to_string(&evidence).unwrap();
        assert!(!encoded.contains("synthetic private startup details"));
        assert_eq!(
            serde_json::from_str::<Terminal>(&encoded).unwrap(),
            evidence
        );
    }

    #[test]
    fn created_failure_still_refuses_uncertain_or_contradictory_state() {
        let (resource, mut value) = fixture();
        value["State"]["Running"] = json!(false);
        value["State"]["Status"] = json!("created");
        value["State"]["Pid"] = json!(0);
        value["State"]["ExitCode"] = json!(128);
        for (field, invalid) in [
            ("Running", json!(true)),
            ("Running", json!(null)),
            ("Pid", json!(1)),
            ("Pid", json!(-1)),
            ("Paused", json!(true)),
            ("Restarting", json!(true)),
            ("Dead", json!(true)),
            ("OOMKilled", json!(true)),
            ("OOMKilled", json!(null)),
            ("ExitCode", json!(-1)),
            ("ExitCode", json!(256)),
            ("ExitCode", json!(1.5)),
            ("ExitCode", json!("128")),
            ("ExitCode", json!(null)),
        ] {
            let mut changed = value.clone();
            changed["State"][field] = invalid;
            assert!(prepare(&resource, &changed).is_err(), "{field}");
            assert!(terminal(&resource, &changed, false).is_err(), "{field}");
        }
        assert!(terminal(&resource, &value, true).is_err());
    }

    #[test]
    fn accepts_docker_defaults_and_known_signals_rejects_malformed_policy() {
        for signal in [
            json!(null),
            json!(""),
            json!("SIGTERM"),
            json!("WINCH"),
            json!("64"),
        ] {
            assert!(signal_valid(&signal));
        }
        for signal in [
            json!(false),
            json!(9),
            json!("0"),
            json!("65"),
            json!("09"),
            json!("TERM\n"),
            json!("INVALID"),
        ] {
            assert!(!signal_valid(&signal));
        }
    }

    #[test]
    fn disarm_and_inspect_skips_update_and_second_get_for_no_or_empty_policy() {
        let (resource, mut value) = fixture();
        for policy_name in ["no", ""] {
            value["HostConfig"] =
                json!({"RestartPolicy": {"Name": policy_name, "MaximumRetryCount": 0}});
            let mut inspects = 0usize;
            let mut disarms = 0usize;
            let (observed, disarmed_now) = disarm_and_inspect_with(
                &resource,
                || {
                    inspects += 1;
                    Ok(Some(value.clone()))
                },
                |_| {
                    disarms += 1;
                    Ok(())
                },
            )
            .unwrap()
            .unwrap();
            assert!(!disarmed_now, "policy={policy_name:?}");
            assert_eq!(observed["Id"], value["Id"]);
            assert_eq!(inspects, 1, "policy={policy_name:?}");
            assert_eq!(disarms, 0, "policy={policy_name:?}");
        }
    }

    #[test]
    fn disarm_and_inspect_updates_and_reinspects_admitted_restart_policies() {
        use super::super::restart_policy::RestartPolicy;
        for (admitted, name, max_retry) in [
            (RestartPolicy::UnlessStopped, "unless-stopped", 0),
            (
                RestartPolicy::OnFailure {
                    maximum_retry_count: 3,
                },
                "on-failure",
                3,
            ),
            (RestartPolicy::Always, "always", 0),
        ] {
            let (mut resource, mut armed) = fixture();
            resource.restart_policy = Some(admitted);
            armed["HostConfig"] =
                json!({"RestartPolicy": {"Name": name, "MaximumRetryCount": max_retry}});
            let mut disarmed = armed.clone();
            disarmed["HostConfig"] =
                json!({"RestartPolicy": {"Name": "no", "MaximumRetryCount": 0}});
            let mut inspects = 0usize;
            let mut disarmed_ids = Vec::new();
            let (observed, disarmed_now) = disarm_and_inspect_with(
                &resource,
                || {
                    inspects += 1;
                    Ok(Some(if inspects == 1 {
                        armed.clone()
                    } else {
                        disarmed.clone()
                    }))
                },
                |id| {
                    disarmed_ids.push(id.to_owned());
                    Ok(())
                },
            )
            .unwrap()
            .unwrap();
            assert!(disarmed_now, "policy={name}");
            assert_eq!(inspects, 2, "policy={name}");
            assert_eq!(
                disarmed_ids,
                vec![resource.id.clone().unwrap()],
                "policy={name}"
            );
            assert_eq!(observed["HostConfig"]["RestartPolicy"]["Name"], "no");
        }

        // Unadmitted foreign policy refuses without calling disarm or re-inspecting.
        let (resource, mut foreign) = fixture();
        foreign["HostConfig"] =
            json!({"RestartPolicy": {"Name": "unless-stopped", "MaximumRetryCount": 0}});
        let mut inspects = 0usize;
        let mut disarms = 0usize;
        let err = disarm_and_inspect_with(
            &resource,
            || {
                inspects += 1;
                Ok(Some(foreign.clone()))
            },
            |_| {
                disarms += 1;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "graph_restart_policy");
        assert_eq!(inspects, 1);
        assert_eq!(disarms, 0);
    }
}
