//! Same-boot owner-death recovery. This is deliberately independent of the
//! previous-boot recovery contract and never manufactures a Coordinator ACK.
use super::legacy_cleanup_enrollment as enrollment;
use super::*;
use crate::provider::relay_owner::publication::dead;
use sha2::{Digest, Sha256};
use std::path::Path;
mod relay;
const FILE: &str = "live-owner-cleanup.json";
const ENROLLED_VERSION_OFFSET: u8 = 2;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    version: u8,
    boot: String,
    original: Receipt,
    original_sha256: String,
    foreground_sha256: String,
    relay: relay::Selection,
    environment: Value,
    bridges: bridges::cleanup::Selection,
    prior_bridges: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enrollment: Option<enrollment::Selection>,
    listeners_retired: bool,
    complete_sha256: Option<String>,
}
/// Dispatch only an exact completed recovery generation; history is inert.
pub(super) fn current_completion(
    root: &std::path::Path,
    receipt: &Receipt,
) -> Result<bool, CandidateError> {
    if !exists(&root.join(FILE))? {
        return Ok(false);
    }
    let intent: Intent = state::read(&root.join(FILE))?;
    let complete = digest(receipt)?;
    Ok(intent.complete_sha256.as_deref() == Some(complete.as_str()))
}

/// The original receipt digest of a same-boot recovery whose durable intent exists but
/// whose recovery has not finished, so an interrupted `hack down --recover` resumes it
/// by its own selection. Unfinished means cleanup is still pending, or cleanup completed
/// for this exact receipt while a retirement effect of `finish_retirement` remains: the
/// stale publication, or this run's dependency reservation (released last).
/// Selection only: `recover_live_owner` revalidates the intent against current evidence.
pub(super) fn resumable_selection(
    candidate: &Candidate,
    root: &Path,
    receipt: &Receipt,
    publication_present: bool,
) -> Result<Option<String>, CandidateError> {
    if !exists(&root.join(FILE))? {
        return Ok(None);
    }
    let intent: Intent = state::read(&root.join(FILE))?;
    let current = digest(receipt)?;
    let remaining =
        publication_present || dependency_slots::reservation_recorded(candidate, &receipt.run)?;
    Ok(
        unfinished(intent.complete_sha256.as_deref(), &current, remaining)
            .then_some(intent.original_sha256),
    )
}
/// Cleanup not yet complete, or complete for this exact receipt with a retirement effect
/// remaining. A completed recovery of an older receipt is history.
fn unfinished(complete: Option<&str>, current: &str, retirement_remaining: bool) -> bool {
    complete.is_none_or(|complete| retirement_remaining && complete == current)
}

/// Select an independent data-removal request from the exact completed same-boot
/// generation. A retry pins the entire committed proof, not just receipt phases.
pub(super) fn removal_selection(
    root: &Path,
    receipt: &Receipt,
    boot: &str,
    expected: Option<&str>,
) -> Result<dead_owner_cleanup::RemovalProof, CandidateError> {
    if exists(&root.join("live-owner-cleanup.pending"))? {
        return Err(refused());
    }
    let intent: Intent = state::read(&root.join(FILE))?;
    validate(&intent, receipt, &intent.original_sha256, boot)?;
    let complete = intent.complete_sha256.as_deref().ok_or_else(refused)?;
    let proof = digest(&intent)?;
    match expected {
        None if receipt.phase == "stopped-data-retained" && digest(receipt)? == complete => {}
        Some(value)
            if value == proof
                && ["stopped-data-retained", "cleanup-intent", "removed"]
                    .contains(&receipt.phase.as_str()) => {}
        _ => return Err(refused()),
    }
    Ok(dead_owner_cleanup::RemovalProof {
        owner: intent.foreground_sha256,
        complete: complete.into(),
        digest: proof,
    })
}

fn refused() -> CandidateError {
    error(
        "graph_live_owner_recovery",
        "Same-boot recovery requires an unchanged graph with settled startup bindings, confirmed dead foreground/relay owner, held publication locks, and exact cleanup inventories; evidence retained.",
    )
}
fn digest(value: &impl Serialize) -> Result<String, CandidateError> {
    Ok(format!(
        "{:x}",
        crate::Hex(Sha256::digest(
            serde_json::to_vec_pretty(value).map_err(|_| refused())?
        ))
    ))
}
fn exists(path: &Path) -> Result<bool, CandidateError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(state::io(e)),
    }
}
fn no_pending(root: &Path, receipt: &Receipt) -> Result<(), CandidateError> {
    for name in [
        "state.pending",
        "one-off.json",
        "one-off.pending",
        "one-off-normalization.json",
        "dependency-rebind.pending",
        "dead-owner-cleanup.pending",
        "relay-cleanup-bridges.pending",
    ] {
        if exists(&root.join(name))? {
            return Err(refused());
        }
    }
    startup::require_dependency_rebind_complete(root, receipt)?;
    dead_owner_cleanup::require_historical_recovery(root, receipt)
}
/// Advisory selection only. Recovery repeats the settled binding and journal
/// checks under the provider lease and exact dead-publication witnesses.
pub(super) fn failed_start_recoverable(root: &Path, receipt: &Receipt) -> bool {
    matches!(
        receipt.phase.as_str(),
        "failed-retained" | "preparing" | "restoring"
    ) && recoverable_settled(receipt).is_ok()
        && no_pending(root, receipt).is_ok()
}

fn recoverable_settled(receipt: &Receipt) -> Result<(), CandidateError> {
    settled_startup(receipt)?;
    if receipt.relay_cleanup.is_some() {
        return Err(refused());
    }
    Ok(())
}
// This module only admits exact-dead-owner recovery. Its callers validate new
// recovery intents, resume those same intents, and archive completed prior
// recoveries; this predicate is never a readiness check for up or restore.
fn settled_startup(receipt: &Receipt) -> Result<(), CandidateError> {
    let startup = receipt.relay_startup.as_ref().ok_or_else(refused)?;
    let starting = matches!(receipt.phase.as_str(), "preparing" | "restoring");
    if (!starting
        && !matches!(
            receipt.phase.as_str(),
            "ready-observed"
                | STARTED_OBSERVED
                | SLEEP_INTENT
                | SLEEPING
                | WAKE_INTENT
                | "failed-retained"
                | "reconciled-cleanup-only"
        ))
        || !startup.valid(receipt)
        || startup.services.values().any(|s| {
            !matches!(
                s.phase,
                startup::Phase::Released | startup::Phase::Completed
            ) && !(starting && s.phase == startup::Phase::Prepared)
        })
    {
        return Err(refused());
    }
    initializer_cache::require_resolved(receipt)
}
fn validate(
    intent: &Intent,
    receipt: &Receipt,
    expected: &str,
    boot: &str,
) -> Result<(), CandidateError> {
    if let Some(enrollment) = &intent.enrollment {
        settled_startup(&intent.original)?;
        enrollment.validate(&intent.original)?;
    } else {
        recoverable_settled(&intent.original)?;
    }
    intent.relay.validate()?;
    if intent.version
        != intent.relay.version()
            + if intent.enrollment.is_some() {
                ENROLLED_VERSION_OFFSET
            } else {
                0
            }
        || intent.boot != boot
        || boot.is_empty()
        || !hex(expected, 64)
        || intent.original_sha256 != expected
        || digest(&intent.original)? != expected
        || !hex(&intent.foreground_sha256, 64)
        || !cleanup_enrollment::matches_cleanup_progress(&intent.original, receipt)?
        || intent
            .complete_sha256
            .as_deref()
            .is_some_and(|v| !hex(v, 64) || !intent.listeners_retired)
    {
        return Err(refused());
    }
    Ok(())
}
fn save(root: &Path, intent: &Intent) -> Result<(), CandidateError> {
    // Interrupted bytes are evidence only; current committed state and held
    // witnesses supply authority for this exact retry.
    journal::retain_file(
        root,
        "live-owner-cleanup.pending",
        "live-owner-cleanup-recovery",
        2 * 1024 * 1024,
    )?;
    state::write(&root.join(FILE), intent)
}
fn stop_listeners(
    engine: &Engine<'_>,
    receipt: &Receipt,
    verify: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    let startup = receipt.relay_startup.as_ref().ok_or_else(refused)?;
    for (name, service) in &startup.services {
        // Validated Prepared bindings have no process. ProvisionIntent is
        // deliberately excluded because a listener could lack a durable identity.
        if matches!(
            service.phase,
            startup::Phase::Prepared | startup::Phase::Completed
        ) {
            continue;
        }
        let resource = receipt
            .resources
            .get(&format!("container:{name}"))
            .ok_or_else(refused)?;
        let value = inspect_resource(engine, receipt, resource)?.ok_or_else(refused)?;
        if value["State"]["StartedAt"].as_str() != service.started_at.as_deref() {
            return Err(refused());
        }
        let (uid, gid) = launcher::identity(&value["Config"])?;
        for binding in service.bindings.values() {
            let process = binding.process.ok_or_else(refused)?;
            verify()?;
            let address = dependency_address(binding.slot, &binding.aliases)?;
            let container = resource.id.as_deref().ok_or_else(refused)?;
            let stop = || {
                engine.guest().stop_orphan_relay_listener(
                    crate::provider::lifecycle::RelayLaunch {
                        container,
                        uid,
                        gid,
                        slot: binding.slot,
                        port: binding.port,
                        address,
                    },
                    process,
                    Duration::from_secs(15),
                )
            };
            if let Err(err) = stop() {
                if !receipt.sleep_pending.is_empty()
                    && super::sleep::thaw_paused_for_cleanup_retry(engine, receipt, &verify)?
                {
                    verify()?;
                    stop()?;
                } else {
                    return Err(err);
                }
            }
        }
    }
    Ok(())
}
fn archive_prior(root: &Path, current: &Receipt, expected: &str) -> Result<(), CandidateError> {
    if !exists(&root.join(FILE))? {
        return Ok(());
    }
    let prior: Intent = state::read(&root.join(FILE))?;
    if prior.original_sha256 == expected {
        return Ok(());
    }
    settled_startup(current)?;
    if digest(current)? != expected || exists(&root.join("live-owner-cleanup.pending"))? {
        return Err(refused());
    }
    validate(&prior, &prior.original, &prior.original_sha256, &prior.boot)?;
    if prior
        .complete_sha256
        .as_deref()
        .is_none_or(|hash| !hex(hash, 64))
        || prior.original.run != current.run
        || prior.original.owner != current.owner
        || prior.original.namespace != current.namespace
        || prior.original.plan_id != current.plan_id
        || !restore_history::confirms_prior_generation(root, current)?
        || !prior.original.resources.iter().any(|(key, r)| {
            r.kind == Kind::Container
                && r.id != current.resources.get(key).and_then(|v| v.id.clone())
        })
    {
        return Err(refused());
    }
    // This is diagnostic history, not current cleanup authority. Keep exactly
    // the immediately prior completed proof, independently of the bounded
    // restore-history window. Atomic replacement cannot strand a new recovery
    // merely because the oldest restored generation was evicted.
    let target = root.join("live-owner-cleanup-previous.json");
    if exists(&target)? {
        let previous: Intent = state::read(&target)?;
        validate(
            &previous,
            &previous.original,
            &previous.original_sha256,
            &previous.boot,
        )?;
        if previous
            .complete_sha256
            .as_deref()
            .is_none_or(|hash| !hex(hash, 64))
            || previous.original.run != current.run
            || previous.original.owner != current.owner
            || previous.original.namespace != current.namespace
            || previous.original.plan_id != current.plan_id
        {
            return Err(refused());
        }
    }
    fs::rename(root.join(FILE), target).map_err(state::io)?;
    fs::File::open(root)
        .and_then(|f| f.sync_all())
        .map_err(state::io)
}
fn prior_bridges(
    engine: &Engine<'_>,
    root: &Path,
    receipt: &Receipt,
) -> Result<Option<Value>, CandidateError> {
    if !exists(&root.join("relay-cleanup-bridges.json"))? {
        return Ok(None);
    }
    let stopped =
        restore_history::latest_for_bridge_recovery(root, receipt)?.ok_or_else(refused)?;
    if stopped.phase != "stopped-data-retained"
        || !stopped.resources.iter().any(|(key, r)| {
            r.kind == Kind::Container
                && r.id != receipt.resources.get(key).and_then(|v| v.id.clone())
        })
    {
        return Err(refused());
    }
    let selected = bridges::cleanup::read(engine, &stopped, root)?;
    Ok(Some(serde_json::to_value(selected).map_err(|_| refused())?))
}
/// Explicitly recover a provably owned dead run in the currently running
/// pool. Sibling graphs and persistent data are not selected. Completed recovery
/// retires the selected stale publications before releasing the provider lease.
pub fn recover_live_owner(
    candidate: &Candidate,
    run: &str,
    expected: &str,
) -> Result<Value, CandidateError> {
    if !hex(run, 32) || !hex(expected, 64) {
        return Err(refused());
    }
    let engine = Engine::connect_cleanup_wait(candidate)?;
    let (mut receipt, root) = load(candidate, &engine, run)?;
    let mut dead = None;
    let reconciled;
    let expected = if matches!(
        receipt.phase.as_str(),
        "ready-observed" | "reconciled-cleanup-only"
    ) && exists(&root.join("state.pending"))?
    {
        if digest(&receipt)? != expected {
            return Err(refused());
        }
        let foreground = foreground::DeadOwner::acquire(candidate, run)?;
        foreground.verify_retirement_ready()?;
        settled_startup(&receipt)?;
        // A crash can leave the *first* admission write pending. In that case
        // the committed receipt has no extending marker and the new names
        // were never authorized. In all cases pending bytes are evidence only.
        receipt = reconcile_receipt(&engine, receipt, &root)?;
        reconciled = digest(&receipt)?;
        dead = Some(foreground);
        reconciled.as_str()
    } else {
        expected
    };
    no_pending(&root, &receipt)?;
    if exists(&root.join(FILE))? {
        let intent: Intent = state::read(&root.join(FILE))?;
        if intent.original_sha256 == expected && intent.complete_sha256.is_some() {
            validate(&intent, &receipt, expected, engine.guest().boot_id())?;
            finish_retirement(candidate, &engine, &receipt, &root, &intent)?;
            return Ok(
                json!({"run":run,"phase":receipt.phase,"recovered":true,"data_retained":true,"same_boot":true,"publisher_retired":true}),
            );
        }
    }
    let foreground = dead.map_or_else(|| foreground::DeadOwner::acquire(candidate, run), Ok)?;
    foreground.verify_retirement_ready()?;
    let startup = receipt.relay_startup.as_ref().ok_or_else(refused)?;
    let context = host_relay::context(&receipt.owner, engine.guest().boot_id())?;
    let relay =
        dead::CleanupWitness::acquire(&startup.control_root, context, foreground.process())?;
    if matches!(relay, dead::CleanupWitness::Absent(_)) {
        relay::require_scoped_root(candidate, &receipt, engine.guest().boot_id())?;
        relay::verify_receipt(&root, &receipt)?;
    }
    archive_prior(&root, &receipt, expected)?;
    let mut intent = if exists(&root.join(FILE))? {
        state::read::<Intent>(&root.join(FILE))?
    } else {
        settled_startup(&receipt)?;
        if digest(&receipt)? != expected {
            return Err(refused());
        }
        host_relay::cleanup_preflight(&engine, &receipt, &root, false)?;
        for resource in receipt.resources.values() {
            inspect_resource(&engine, &receipt, resource)?;
        }
        let enrollment =
            enrollment::Selection::capture(&engine, &receipt, &root, &relay, foreground.process())?;
        let selected = relay::Selection::capture(&relay, foreground.process())?;
        let authority = digest(&(expected, foreground.fingerprint(), &selected))?;
        let verify = || {
            engine.guest().verify()?;
            foreground.verify_retirement_ready()?;
            relay.verify()?;
            relay::verify_receipt(&root, &receipt)
        };
        // An older owner may already have enrolled cleanup before its publisher
        // stop failed. Keep that exact bridge selection, rather than capturing
        // partially retired helpers as a new inventory.
        let bridges = if enrollment.is_some() {
            bridges::cleanup::read(&engine, &receipt, &root)?
        } else {
            bridges::cleanup::normalization::normalize(
                candidate, &engine, &receipt, &root, &authority, &verify,
            )?;
            bridges::cleanup::capture(candidate, &engine, &receipt)?
        };
        Intent {
            version: selected.version()
                + if enrollment.is_some() {
                    ENROLLED_VERSION_OFFSET
                } else {
                    0
                },
            boot: engine.guest().boot_id().into(),
            original: receipt.clone(),
            original_sha256: expected.into(),
            foreground_sha256: foreground.fingerprint(),
            relay: selected,
            environment: serde_json::to_value(environment::cleanup_inventory(
                candidate, &engine, &receipt, &root,
            )?)
            .map_err(|_| refused())?,
            bridges,
            prior_bridges: if enrollment.is_some() {
                None
            } else {
                prior_bridges(&engine, &root, &receipt)?
            },
            enrollment,
            listeners_retired: false,
            complete_sha256: None,
        }
    };
    validate(&intent, &receipt, expected, engine.guest().boot_id())?;
    if intent.foreground_sha256 != foreground.fingerprint() {
        return Err(refused());
    }
    intent.relay.verify(&relay, foreground.process())?;
    enrollment::verify(
        intent.enrollment.as_ref(),
        &intent.original,
        &intent.boot,
        &relay,
        foreground.process(),
    )?;
    startup::require_dependency_rebind_recovery_complete(&root, &intent.original, &intent.boot)?;
    foreground.verify_retirement_ready()?;
    relay.verify()?;
    host_relay::cleanup_preflight(&engine, &receipt, &root, false)?;
    let environment = environment::cleanup_inventory(candidate, &engine, &receipt, &root)?;
    if serde_json::to_value(&environment).map_err(|_| refused())? != intent.environment {
        return Err(refused());
    }
    bridges::cleanup::verify_live_remaining(candidate, &engine, &receipt, &intent.bridges)?;
    save(&root, &intent)?;
    #[cfg(test)]
    fault_pause(&root, run, "live-owner-after-intent")?;
    crate::provider::publication::retire_run(candidate, &receipt.owner, run, &|| {
        engine.guest().verify()?;
        foreground.verify_retirement_ready()?;
        relay.verify()?;
        enrollment::verify(
            intent.enrollment.as_ref(),
            &intent.original,
            &intent.boot,
            &relay,
            foreground.process(),
        )
    })?;
    let verify = || {
        engine.guest().verify()?;
        foreground.verify_retirement_ready()?;
        relay.verify()?;
        enrollment::verify(
            intent.enrollment.as_ref(),
            &intent.original,
            &intent.boot,
            &relay,
            foreground.process(),
        )?;
        crate::provider::publication::require_run_absent(candidate, &intent.original.owner, run)?;
        if matches!(relay, dead::CleanupWitness::Absent(_)) {
            relay::verify_receipt(&root, &intent.original)?;
        }
        Ok(())
    };
    if !intent.listeners_retired {
        if super::sleep::is_sleep_phase(&receipt.phase)
            || !receipt.sleep_pending.is_empty()
            || !receipt.wake_pending.is_empty()
        {
            super::sleep::thaw_for_cleanup(&engine, &mut receipt, &root, false, &verify)?;
            verify()?;
        }
        stop_listeners(&engine, &receipt, &verify)?;
        verify()?;
        intent.listeners_retired = true;
        save(&root, &intent)?;
    }
    bridges::cleanup::verify_recovery_file(&root, &intent.bridges, intent.prior_bridges.as_ref())?;
    verify()?;
    bridges::cleanup::recover_persist(&root, &intent.bridges)?;
    let cleaned = cleanup_owned_fenced(
        candidate,
        &engine,
        receipt,
        &root,
        false,
        matches!(relay, dead::CleanupWitness::Absent(_)),
        verify,
    )?;
    host_relay::inspect_cleanup(
        candidate,
        &engine,
        &cleaned,
        false,
        &environment,
        &intent.bridges,
    )?;
    verify()?;
    intent.complete_sha256 = Some(digest(&cleaned)?);
    save(&root, &intent)?;
    #[cfg(test)]
    fault_pause(&root, run, "live-owner-after-completion")?;
    // Commit independently verified owned absence before archival. A crash during
    // a rename resumes through the completed intent, never through host adoption.
    drop(relay);
    drop(foreground);
    finish_retirement(candidate, &engine, &cleaned, &root, &intent)?;
    Ok(
        json!({"run":run,"phase":cleaned.phase,"recovered":true,"data_retained":true,"same_boot":true,"publisher_retired":true}),
    )
}

/// A committed completion digest follows independent guest/helper/namespace
/// confirmation. It is not invalidated by a sibling reusing a released bridge
/// slot. Reinspect this graph's resources; never touch a later slot generation.
fn finish_retirement(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
    root: &Path,
    intent: &Intent,
) -> Result<(), CandidateError> {
    if receipt.phase != "stopped-data-retained"
        || intent.complete_sha256.as_deref() != Some(digest(receipt)?.as_str())
    {
        return Err(refused());
    }
    host_relay::cleanup_preflight(engine, receipt, root, false)?;
    verify_retired_resources(engine, receipt)?;
    startup::verify_cleanup(engine, receipt)?;
    probes::verify_cleanup(engine, receipt)?;
    let publisher = foreground::transport::root(candidate, &receipt.run)?;
    acknowledged_publisher::require_no_pending_missing_lock(candidate, &receipt.run)?;
    let publisher_lock = state::Lock::acquire_existing(&publisher)?;
    acknowledged_publisher::require_no_pending_missing_lock(candidate, &receipt.run)?;
    let process = foreground::transport::selected_retirement_process(
        candidate,
        &receipt.run,
        &intent.foreground_sha256,
        &digest(receipt)?,
        &publisher_lock,
    )?;
    let absent = intent
        .relay
        .absent_witness(candidate, receipt, &intent.boot, &process)?;
    let verify = || {
        engine.guest().verify()?;
        if let Some(enrollment) = &intent.enrollment {
            enrollment.verify_raw(&intent.original)?;
        }
        crate::provider::publication::require_run_absent(candidate, &receipt.owner, &receipt.run)?;
        if let Some(witness) = &absent {
            let current = foreground::transport::selected_retirement_process(
                candidate,
                &receipt.run,
                &intent.foreground_sha256,
                &digest(receipt)?,
                &publisher_lock,
            )?;
            intent.relay.verify(witness, &current)?;
            relay::verify_receipt(root, &intent.original)?;
        }
        Ok(())
    };
    archive_completed_refresh(root, &intent.original, receipt, &intent.boot, &verify)?;
    let startup = receipt.relay_startup.as_ref().ok_or_else(refused)?;
    if let relay::Selection::Present(selected) = &intent.relay {
        dead::retire(
            &startup.control_root,
            host_relay::context(&receipt.owner, &intent.boot)?,
            selected,
        )?;
    }
    foreground::transport::retire_recovered_publisher_locked_fenced(
        candidate,
        &receipt.run,
        &intent.foreground_sha256,
        &digest(receipt)?,
        None,
        &publisher_lock,
        &verify,
    )?;
    verify()?;
    dependency_slots::recover_cleaned(candidate, receipt, None)?;
    verify()
}

pub(super) fn verify_retired_resources(
    engine: &impl Inspection,
    receipt: &Receipt,
) -> Result<(), CandidateError> {
    for resource in receipt.resources.values() {
        let observed = inspect_resource(engine, receipt, resource)?;
        if resource.kind == Kind::Volume {
            // A reserved content-addressed cache can already exist for
            // another graph. Inspection still requires matching ownership.
            let retained = plan_reconcile::retained_volume(resource);
            if (retained && observed.is_none())
                || (!retained && resource.cache.is_none() && observed.is_some())
            {
                return Err(refused());
            }
        } else {
            let mut by_name = resource.clone();
            by_name.id = None;
            if resource.phase != "absent"
                || observed.is_some()
                || inspect_resource(engine, receipt, &by_name)?.is_some()
            {
                return Err(refused());
            }
        }
    }
    Ok(())
}

/// Completed cleanup grants archival, not refresh replay. The same exact ready
/// generation is checked again on retry, including a journal already moved by
/// an interrupted owned rename.
fn archive_completed_refresh(
    root: &Path,
    original: &Receipt,
    cleaned: &Receipt,
    boot: &str,
    verify: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    let generation = service_exec_generation(original)?;
    if exists(&root.join("dependency-rebind.json"))?
        || exists(&root.join(format!("dependency-rebind-history-{generation}")))?
    {
        startup::archive_retired_dependency_rebind(root, original, cleaned, boot, verify)
    } else {
        startup::require_dependency_rebind_recovery_complete(root, original, boot)
    }
}

/// A superseded cleanup is inert history. Prefer its exact stopped generation;
/// verified truncation may establish replacement of a validated original after
/// that completion is evicted. Neither path supplies current cleanup authority.
pub(super) fn require_historical_recovery(
    root: &Path,
    current: &Receipt,
) -> Result<(), CandidateError> {
    if exists(&root.join("live-owner-cleanup.pending"))? {
        return Err(refused());
    }
    if !exists(&root.join(FILE))? {
        return Ok(());
    }
    let prior: Intent = state::read(&root.join(FILE))?;
    let complete = prior.complete_sha256.as_deref().ok_or_else(refused)?;
    let stopped = restore_history::completed_for_recovery(root, current, complete)?;
    let historical = stopped.as_ref().unwrap_or(&prior.original);
    validate(&prior, historical, &prior.original_sha256, &prior.boot)?;
    if stopped.is_none()
        && (prior.original.version != current.version
            || prior.original.run != current.run
            || prior.original.owner != current.owner
            || prior.original.namespace != current.namespace
            || prior.original.plan_id != current.plan_id
            || !restore_history::confirms_truncated_newer_generation(
                root,
                current,
                &prior.original,
            )?)
    {
        return Err(refused());
    }
    if !prior.listeners_retired
        || !historical.resources.iter().any(|(key, old)| {
            old.kind == Kind::Container
                && old.id.as_ref().is_some_and(|id| {
                    current
                        .resources
                        .get(key)
                        .and_then(|now| now.id.as_ref())
                        .is_some_and(|current_id| current_id != id)
                })
        })
    {
        return Err(refused());
    }
    Ok(())
}

pub(super) fn retained(root: &Path, receipt: &Receipt) -> Result<bool, CandidateError> {
    if !exists(&root.join(FILE))? {
        return Ok(false);
    }
    if exists(&root.join("live-owner-cleanup.pending"))? {
        return Err(refused());
    }
    let intent: Intent = state::read(&root.join(FILE))?;
    if digest(&state::read::<Receipt>(&root.join("state.json"))?)? != digest(receipt)? {
        return Err(refused());
    }
    if intent.complete_sha256.as_deref() != Some(digest(receipt)?.as_str()) {
        validate(
            &intent,
            &intent.original,
            &intent.original_sha256,
            &intent.boot,
        )?;
        if intent
            .complete_sha256
            .as_deref()
            .is_none_or(|hash| !hex(hash, 64))
            || intent.original.run != receipt.run
            || intent.original.owner != receipt.owner
            || intent.original.namespace != receipt.namespace
            || intent.original.plan_id != receipt.plan_id
            || receipt.phase != "stopped-data-retained"
            || !restore_history::confirms_prior_generation(root, receipt)?
        {
            return Err(refused());
        }
        cleanup_enrollment::retention_receipt(receipt, false)?;
        return Ok(false);
    }
    validate(&intent, receipt, &intent.original_sha256, &intent.boot)?;
    if receipt.phase != "stopped-data-retained"
        || intent.complete_sha256.as_deref() != Some(digest(receipt)?.as_str())
        || digest(&state::read::<Receipt>(&root.join("state.json"))?)? != digest(receipt)?
    {
        return Err(refused());
    }
    Ok(true)
}
pub(super) fn retire(
    candidate: &Candidate,
    run: &str,
    expected_owner: &str,
) -> Result<Option<Value>, CandidateError> {
    let engine = Engine::connect_cleanup_wait(candidate)?;
    let (receipt, root) = load(candidate, &engine, run)?;
    if !exists(&root.join(FILE))? {
        return Ok(None);
    }
    no_pending(&root, &receipt)?;
    if receipt.owner != expected_owner || !retained(&root, &receipt)? {
        return Err(refused());
    }
    let intent: Intent = state::read(&root.join(FILE))?;
    validate(
        &intent,
        &receipt,
        &intent.original_sha256,
        engine.guest().boot_id(),
    )?;
    finish_retirement(candidate, &engine, &receipt, &root, &intent)?;
    Ok(Some(
        json!({"run":run,"publisher_retired":true,"data_retained":true,"same_boot":true}),
    ))
}

#[cfg(test)]
mod resumable_tests {
    #[test]
    fn only_an_unfinished_recovery_is_resumed() {
        // Interrupted after the cleanup intent: resumed whatever the receipt shows.
        assert!(super::unfinished(None, "a", true));
        assert!(super::unfinished(None, "a", false));
        // Cleanup completed for this receipt but a retirement effect remains.
        assert!(super::unfinished(Some("a"), "a", true));
        // Fully retired, or a completed recovery of an older generation: history.
        assert!(!super::unfinished(Some("a"), "a", false));
        assert!(!super::unfinished(Some("a"), "b", true));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn receipt() -> Receipt {
        serde_json::from_value(json!({"version":1,"run":"a".repeat(32),"owner":"b".repeat(32),"namespace":"c".repeat(64),"plan_id":"d".repeat(64),"phase":"ready-observed","readiness":{},"resources":{},"relay_startup":{"control_only":true,"guest_root":null,"control_root":"/private/owned","artifact":"e".repeat(64),"services":{}}})).unwrap()
    }
    #[test]
    fn current_recovery_dispatch_does_not_select_historical_completion() {
        let fixture = super::super::tests::Fixture::new();
        let mut receipt = receipt();
        receipt.phase = "stopped-data-retained".into();
        assert!(!current_completion(&fixture.0, &receipt).unwrap());
        let mut proof = completed(receipt.clone());
        proof.complete_sha256 = Some(digest(&receipt).unwrap());
        let path = fixture.0.join(FILE);
        state::write(&path, &proof).unwrap();
        let before = fs::read(&path).unwrap();
        assert!(current_completion(&fixture.0, &receipt).unwrap());
        receipt.owner = "9".repeat(32);
        assert!(!current_completion(&fixture.0, &receipt).unwrap());
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::write(&path, b"unconfirmed").unwrap();
        assert!(current_completion(&fixture.0, &receipt).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"unconfirmed");
    }

    #[test]
    fn a_started_graph_is_recovered_on_the_same_boot_like_a_ready_one() {
        // `settled_startup`, then the relay check `recover_live_owner` repeats
        // before and after its cleanup moves the receipt on.
        let mut started = receipt();
        started.phase = "preparing".into();
        mark_started(&mut started).unwrap();
        assert_eq!(started.phase, STARTED_OBSERVED);
        recoverable_settled(&started).unwrap();
        let fixture = super::super::tests::Fixture::new();
        state::write(&fixture.0.join("state.json"), &started).unwrap();
        relay::verify_receipt(&fixture.0, &started).unwrap();
        let mut moved = started.clone();
        moved.set_phase("preparing");
        state::write(&fixture.0.join("state.json"), &moved).unwrap();
        assert!(relay::verify_receipt(&fixture.0, &started).is_err());
        moved.set_phase("cleanup-intent");
        state::write(&fixture.0.join("state.json"), &moved).unwrap();
        relay::verify_receipt(&fixture.0, &started).unwrap();
        let mut restarting = receipt();
        restarting.phase = "restarting".into();
        assert!(recoverable_settled(&restarting).is_err());
    }

    #[test]
    fn unfinished_start_recovery_requires_an_enrolled_relay_receipt() {
        let fixture = super::super::tests::Fixture::new();
        for phase in ["preparing", "restoring"] {
            let mut enrolled = receipt();
            enrolled.phase = phase.into();
            recoverable_settled(&enrolled).unwrap();
            assert!(failed_start_recoverable(&fixture.0, &enrolled));

            enrolled.relay_startup = None;
            assert!(recoverable_settled(&enrolled).is_err(), "{phase}");
            assert!(!failed_start_recoverable(&fixture.0, &enrolled));
        }
    }
    #[test]
    fn ready_and_failed_receipts_require_settled_startup_bindings() {
        let fixture = super::super::tests::Fixture::new();
        let mut value = receipt();
        recoverable_settled(&value).unwrap();
        assert!(!failed_start_recoverable(&fixture.0, &value));
        value.phase = "failed-retained".into();
        recoverable_settled(&value).unwrap();
        assert!(failed_start_recoverable(&fixture.0, &value));
        fs::write(fixture.0.join("state.pending"), b"uncertain effect").unwrap();
        assert!(!failed_start_recoverable(&fixture.0, &value));
        fs::remove_file(fixture.0.join("state.pending")).unwrap();
        let mut unsettled = value.clone();
        unsettled.resources.insert(
            "container:web".into(),
            serde_json::from_value(json!({
                "kind":"container","key":"web","name":"owned-web","id":"7".repeat(64),
                "image":format!("sha256:{}", "8".repeat(64)),"phase":"started"
            }))
            .unwrap(),
        );
        let startup = unsettled.relay_startup.as_mut().unwrap();
        startup.control_only = false;
        startup.services.insert(
            "web".into(),
            serde_json::from_value(json!({
                "generation":"6".repeat(32), "phase":"prepared", "started_at":null,
                "bindings":{"content":{"slot":0,"port":8080,"aliases":[],"process":null}}
            }))
            .unwrap(),
        );
        assert!(unsettled.relay_startup.as_ref().unwrap().valid(&unsettled));
        assert!(!failed_start_recoverable(&fixture.0, &unsettled));
        for phase in ["preparing", "restoring"] {
            unsettled.phase = phase.into();
            assert!(failed_start_recoverable(&fixture.0, &unsettled));
            let binding = unsettled
                .relay_startup
                .as_mut()
                .unwrap()
                .services
                .get_mut("web")
                .unwrap();
            binding.phase = startup::Phase::ProvisionIntent;
            assert!(!failed_start_recoverable(&fixture.0, &unsettled));
            unsettled
                .relay_startup
                .as_mut()
                .unwrap()
                .services
                .get_mut("web")
                .unwrap()
                .phase = startup::Phase::Prepared;
        }
        for phase in ["cleanup-intent", "stopped-data-retained"] {
            value.phase = phase.into();
            assert!(recoverable_settled(&value).is_err());
        }
        value = receipt();
        value.relay_startup = None;
        assert!(recoverable_settled(&value).is_err());
    }
    #[test]
    fn enrolled_recovery_versions_require_the_unchanged_legacy_pending_shape() {
        let mut original = receipt();
        original.relay_cleanup = Some(
            serde_json::from_value(json!({
                "version":1,"runtime":([1;16]),"boot":([2;16]),"operation":([3;16]),
                "effect":([4;32]),"control_root":"/private/owned","phase":"pending"
            }))
            .unwrap(),
        );
        assert!(recoverable_settled(&original).is_err());
        let mut selected = completed(original.clone());
        selected.enrollment = Some(
            serde_json::from_value(
                json!({"coordinator_sha256":"1".repeat(64),"fingerprint":"2".repeat(64)}),
            )
            .unwrap(),
        );
        selected.version = 3;
        validate(&selected, &original, &digest(&original).unwrap(), "boot").unwrap();
        selected.version = 1;
        assert!(validate(&selected, &original, &digest(&original).unwrap(), "boot").is_err());
        selected.relay = serde_json::from_value(json!({"absent":{"process":{
            "pid":42,"start_micros":1,"uid":unsafe { libc::geteuid() },"executable":"/runtime"
        },"witness_sha256":"3".repeat(64)}}))
        .unwrap();
        selected.version = 4;
        validate(&selected, &original, &digest(&original).unwrap(), "boot").unwrap();
        selected.version = 2;
        assert!(validate(&selected, &original, &digest(&original).unwrap(), "boot").is_err());
        selected.original.relay_cleanup.as_mut().unwrap().phase =
            cleanup_enrollment::Phase::Confirmed;
        assert!(validate(&selected, &original, &digest(&original).unwrap(), "boot").is_err());
    }
    #[test]
    fn ambiguous_mutations_are_preserved_without_effect() {
        let fixture = super::super::tests::Fixture::new();
        no_pending(&fixture.0, &receipt()).unwrap();
        for name in [
            "state.pending",
            "one-off.json",
            "one-off.pending",
            "dependency-rebind.json",
            "dependency-rebind.pending",
            "relay-cleanup-bridges.pending",
        ] {
            let path = fixture.0.join(name);
            fs::write(&path, b"retained").unwrap();
            assert!(no_pending(&fixture.0, &receipt()).is_err());
            assert_eq!(fs::read(&path).unwrap(), b"retained");
            fs::remove_file(path).unwrap();
        }
    }
    #[test]
    fn completed_terminal_refresh_is_not_a_pending_mutation() {
        let fixture = super::super::tests::Fixture::new();
        let mut receipt = receipt();
        receipt
            .readiness
            .insert("init".into(), Condition::Completed);
        receipt.relay_startup.as_mut().unwrap().services.insert(
            "init".into(),
            serde_json::from_value(json!({"generation":"f".repeat(32),
                "phase":"completed","started_at":null,"bindings":{}}))
            .unwrap(),
        );
        let journal = json!({"version":1,"operation":"e".repeat(32),
            "run":receipt.run,"owner":receipt.owner,"boot":"fixture-boot",
            "expected_generation":"a".repeat(64),"phase":"completed",
            "slots":{},"processes":{},"completed_services":["init"],
            "completed_generation":service_exec_generation(&receipt).unwrap()});
        let path = fixture.0.join("dependency-rebind.json");
        state::write(&path, &journal).unwrap();
        let before = fs::read(&path).unwrap();
        no_pending(&fixture.0, &receipt).unwrap();
        startup::require_dependency_rebind_recovery_complete(&fixture.0, &receipt, "fixture-boot")
            .unwrap();
        assert_eq!(fs::read(&path).unwrap(), before);
        let mut partial = journal.clone();
        partial["phase"] = json!("provisioning");
        state::write(&path, &partial).unwrap();
        let before = fs::read(&path).unwrap();
        assert!(no_pending(&fixture.0, &receipt).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        let mut cleaned = receipt.clone();
        cleaned.phase = "stopped-data-retained".into();
        let generation = service_exec_generation(&receipt).unwrap();
        let history = fixture
            .0
            .join(format!("dependency-rebind-history-{generation}"));
        let mut replaced = journal.clone();
        replaced["completed_generation"] = json!("9".repeat(64));
        state::write(&path, &replaced).unwrap();
        let before = fs::read(&path).unwrap();
        assert!(
            archive_completed_refresh(&fixture.0, &receipt, &cleaned, "fixture-boot", &|| Ok(()),)
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(!history.exists());
        state::write(&path, &journal).unwrap();
        let before = fs::read(&path).unwrap();
        let interrupted = || {
            if history.join("proof.json").exists() && path.exists() {
                Err(refused())
            } else {
                Ok(())
            }
        };
        assert!(archive_completed_refresh(
            &fixture.0, &receipt, &cleaned, "fixture-boot", &interrupted,
        ).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::rename(&path, history.join("dependency-rebind.json")).unwrap();
        for _ in 0..2 {
            archive_completed_refresh(&fixture.0, &receipt, &cleaned, "fixture-boot", &|| Ok(()))
                .unwrap();
        }
        assert_eq!(
            fs::read(history.join("dependency-rebind.json")).unwrap(),
            before
        );
        assert_eq!(
            state::read::<Value>(&history.join("proof.json")).unwrap()["complete"],
            true
        );
    }
    #[test]
    fn immutable_selection_allows_cleanup_progress_but_not_resource_replacement() {
        let value = receipt();
        let mut changed = value.clone();
        changed.phase = "cleanup-intent".into();
        assert!(cleanup_enrollment::matches_cleanup_progress(&value, &changed).unwrap());
        changed.owner = "f".repeat(32);
        assert!(!cleanup_enrollment::matches_cleanup_progress(&value, &changed).unwrap());
        changed = value.clone();
        changed.relay_startup.as_mut().unwrap().control_root = "/private/foreign".into();
        assert!(!cleanup_enrollment::matches_cleanup_progress(&value, &changed).unwrap());
    }
    fn generation(number: u64, phase: &str) -> Receipt {
        let mut value = receipt();
        value.phase = phase.into();
        value.resources.insert(
            "container:web".into(),
            serde_json::from_value(json!({
                "kind":"container","key":"web","name":"owned-web",
                "id":format!("{number:064x}"),"image":null,
                "phase": if phase == "ready-observed" { "started" } else { "absent" }
            }))
            .unwrap(),
        );
        value
    }
    #[test]
    fn an_interrupted_recovery_is_selected_by_its_original_receipt_until_retired() {
        let fixture = super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&fixture.0).unwrap();
        let select = |receipt: &Receipt, publication: bool| {
            resumable_selection(&candidate, &fixture.0, receipt, publication).unwrap()
        };
        let mut current = receipt();
        // No recovery intent: nothing to resume (an unadmitted exit stays refused).
        assert_eq!(select(&current, true), None);
        let mut intent = completed(receipt());
        intent.original_sha256 = "1".repeat(64);
        intent.complete_sha256 = None;
        state::write(&fixture.0.join(FILE), &intent).unwrap();
        // Interrupted after the cleanup intent.
        current.phase = "cleanup-intent".into();
        assert_eq!(select(&current, true), Some("1".repeat(64)));
        current.phase = "stopped-data-retained".into();
        intent.complete_sha256 = Some(digest(&current).unwrap());
        fs::remove_file(fixture.0.join(FILE)).unwrap();
        state::write(&fixture.0.join(FILE), &intent).unwrap();
        // Interrupted after cleanup, before publisher retirement.
        assert_eq!(select(&current, true), Some("1".repeat(64)));
        // Interrupted after both publisher paths were retired but before the
        // dependency reservation was released: still resumed by its receipt.
        let reservations = candidate.state_root.join("run/dependency-assignments");
        state::private_directory(&reservations).unwrap();
        let record = reservations.join(format!("{}.json", current.run));
        fs::write(&record, b"{}").unwrap();
        assert_eq!(select(&current, false), Some("1".repeat(64)));
        // Every retirement effect done: history, not a resumable recovery.
        fs::remove_file(&record).unwrap();
        assert_eq!(select(&current, false), None);
        current.owner = "9".repeat(32);
        assert_eq!(select(&current, true), None);
    }

    fn completed(original: Receipt) -> Intent {
        let mut stopped = original.clone();
        stopped.phase = "stopped-data-retained".into();
        for resource in stopped.resources.values_mut() {
            resource.phase = "absent".into();
        }
        Intent {
            version: 1, boot: "boot".into(), original_sha256: digest(&original).unwrap(),
            foreground_sha256: "f".repeat(64),
            relay: serde_json::from_value(json!({"bytes":[],"record_id":[1,1]})).unwrap(),
            environment: json!([]),
            bridges: serde_json::from_value(json!({"version":1,"owner":original.owner,"boot":"boot","run":original.run,"plan":original.plan_id,"capacity":0,"serial":0,"selected":{}})).unwrap(),
            prior_bridges: None, enrollment: None, listeners_retired: true, complete_sha256: Some(digest(&stopped).unwrap()), original,
        }
    }
    #[test]
    fn same_boot_removal_requires_exact_completion_and_pins_retry_proof() {
        let fixture = super::super::tests::Fixture::new();
        let original = generation(1, "ready-observed");
        let mut stopped = generation(1, "stopped-data-retained");
        let mut intent = completed(original);
        let path = fixture.0.join(FILE);
        state::write(&path, &intent).unwrap();
        let proof = removal_selection(&fixture.0, &stopped, "boot", None).unwrap();
        assert_eq!(proof.owner, intent.foreground_sha256);
        assert_eq!(proof.complete, intent.complete_sha256.clone().unwrap());
        let bytes = fs::read(&path).unwrap();
        for phase in ["stopped-data-retained", "cleanup-intent", "removed"] {
            stopped.phase = phase.into();
            assert!(removal_selection(&fixture.0, &stopped, "boot", Some(&proof.digest)).is_ok());
            assert!(
                removal_selection(&fixture.0, &stopped, "other-boot", Some(&proof.digest)).is_err()
            );
            assert!(
                removal_selection(&fixture.0, &stopped, "boot", Some(&"0".repeat(64))).is_err()
            );
            if phase != "stopped-data-retained" {
                assert!(removal_selection(&fixture.0, &stopped, "boot", None).is_err());
            }
        }
        stopped.phase = "stopped-data-retained".into();
        stopped.resources.get_mut("container:web").unwrap().id = Some("9".repeat(64));
        assert!(removal_selection(&fixture.0, &stopped, "boot", Some(&proof.digest)).is_err());
        stopped = generation(1, "stopped-data-retained");
        for case in 0..5 {
            let mut changed = completed(generation(1, "ready-observed"));
            match case {
                0 => changed.complete_sha256 = None,
                1 => changed.complete_sha256 = Some("9".repeat(64)),
                2 => changed.listeners_retired = false,
                3 => changed.original_sha256 = "9".repeat(64),
                4 => changed.foreground_sha256 = "9".repeat(64),
                _ => unreachable!(),
            }
            state::write(&path, &changed).unwrap();
            assert!(removal_selection(&fixture.0, &stopped, "boot", Some(&proof.digest)).is_err());
        }
        intent.complete_sha256 = Some(digest(&stopped).unwrap());
        state::write(&path, &intent).unwrap();
        fs::write(fixture.0.join("live-owner-cleanup.pending"), b"partial").unwrap();
        assert!(removal_selection(&fixture.0, &stopped, "boot", None).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn absent_relay_completion_supports_independent_removal_selection() {
        let fixture = super::super::tests::Fixture::new();
        let stopped = generation(1, "stopped-data-retained");
        let mut proof = serde_json::to_value(completed(generation(1, "ready-observed"))).unwrap();
        proof["version"] = json!(2);
        proof["relay"] = json!({"absent": {
            "process": {"pid":999999, "start_micros":1, "uid":unsafe {libc::geteuid()}, "executable":"/bin/sleep"},
            "witness_sha256":"a".repeat(64)
        }});
        state::write(&fixture.0.join(FILE), &proof).unwrap();
        let selected = removal_selection(&fixture.0, &stopped, "boot", None).unwrap();
        assert_eq!(selected.complete, digest(&stopped).unwrap());
        removal_selection(&fixture.0, &stopped, "boot", Some(&selected.digest)).unwrap();
        proof["relay"]["absent"]["witness_sha256"] = json!("b".repeat(64));
        state::write(&fixture.0.join(FILE), &proof).unwrap();
        assert!(removal_selection(&fixture.0, &stopped, "boot", Some(&selected.digest)).is_err());
    }

    #[test]
    fn recovery_versions_distinguish_absence_from_legacy_publication() {
        let original = receipt();
        let legacy = completed(original.clone());
        let value = serde_json::to_value(&legacy).unwrap();
        assert!(value["relay"]["bytes"].is_array());
        assert!(value["relay"].get("absent").is_none());
        let restored: Intent = serde_json::from_value(value.clone()).unwrap();
        validate(&restored, &original, &digest(&original).unwrap(), "boot").unwrap();
        let mut absent = value;
        absent["relay"] = json!({"absent": {
            "process": {"pid":999999, "start_micros":1, "uid":unsafe {libc::geteuid()}, "executable":"/bin/sleep"},
            "witness_sha256":"a".repeat(64)
        }});
        let old_version: Intent = serde_json::from_value(absent.clone()).unwrap();
        assert!(validate(&old_version, &original, &digest(&original).unwrap(), "boot").is_err());
        absent["version"] = json!(2);
        let selected: Intent = serde_json::from_value(absent.clone()).unwrap();
        validate(&selected, &original, &digest(&original).unwrap(), "boot").unwrap();
        assert!(
            validate(
                &selected,
                &original,
                &digest(&original).unwrap(),
                "changed-boot"
            )
            .is_err()
        );
        absent["relay"]["absent"]["witness_sha256"] = json!("malformed");
        let malformed: Intent = serde_json::from_value(absent.clone()).unwrap();
        assert!(validate(&malformed, &original, &digest(&original).unwrap(), "boot").is_err());
        absent["relay"]["unexpected"] = json!(true);
        assert!(serde_json::from_value::<Intent>(absent).is_err());
    }
    #[test]
    fn absence_receipt_fence_rejects_changed_bytes_and_resources() {
        let fixture = super::super::tests::Fixture::new();
        let mut original = receipt();
        original.phase = "preparing".into();
        let path = fixture.0.join("state.json");
        state::write(&path, &original).unwrap();
        relay::verify_receipt(&fixture.0, &original).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        bytes.push(b'\n');
        fs::write(&path, &bytes).unwrap();
        assert!(relay::verify_receipt(&fixture.0, &original).is_err());
        let mut changed = original.clone();
        changed.phase = "ready-observed".into();
        state::write(&path, &changed).unwrap();
        assert!(relay::verify_receipt(&fixture.0, &original).is_err());
        changed.phase = "cleanup-intent".into();
        state::write(&path, &changed).unwrap();
        relay::verify_receipt(&fixture.0, &original).unwrap();
        changed.owner = "f".repeat(32);
        state::write(&path, &changed).unwrap();
        assert!(relay::verify_receipt(&fixture.0, &original).is_err());
        changed = original.clone();
        changed.relay_startup.as_mut().unwrap().control_root = "/private/foreign".into();
        state::write(&path, &changed).unwrap();
        assert!(relay::verify_receipt(&fixture.0, &original).is_err());
        changed = original.clone();
        changed.phase = "removed".into();
        state::write(&path, &changed).unwrap();
        assert!(relay::verify_receipt(&fixture.0, &original).is_err());
    }
    #[test]
    fn live_owner_recovery_admits_first_observed_id_and_pins_known_ids() {
        let fixture = super::super::tests::Fixture::new();
        let mut original = generation(1, "preparing");
        let resource = original.resources.get_mut("container:web").unwrap();
        resource.id = None;
        resource.phase = "create-intent".into();
        let intent = completed(original.clone());
        let chosen = &intent.original_sha256;
        let mut observed = original.clone();
        observed.set_phase("cleanup-intent");
        let resource = observed.resources.get_mut("container:web").unwrap();
        resource.id = Some("a".repeat(64));
        resource.cleanup_observed_create = true;
        validate(&intent, &observed, chosen, "boot").unwrap();

        let path = fixture.0.join("state.json");
        state::write(&path, &observed).unwrap();
        relay::verify_receipt(&fixture.0, &original).unwrap();
        relay::verify_receipt(&fixture.0, &observed).unwrap();

        // A selection that already carries the observed ID requires that exact ID.
        let mut different = observed.clone();
        different.resources.get_mut("container:web").unwrap().id = Some("b".repeat(64));
        state::write(&path, &different).unwrap();
        assert_eq!(
            relay::verify_receipt(&fixture.0, &observed)
                .unwrap_err()
                .code,
            refused().code
        );

        let mut pinned = original.clone();
        let resource = pinned.resources.get_mut("container:web").unwrap();
        resource.id = observed.resources["container:web"].id.clone();
        resource.phase = "created".into();
        let pinned_intent = completed(pinned.clone());
        pinned.set_phase("cleanup-intent");
        validate(
            &pinned_intent,
            &pinned,
            &pinned_intent.original_sha256,
            "boot",
        )
        .unwrap();
        pinned.resources.get_mut("container:web").unwrap().id = Some("b".repeat(64));
        assert_eq!(
            validate(
                &pinned_intent,
                &pinned,
                &pinned_intent.original_sha256,
                "boot"
            )
            .unwrap_err()
            .code,
            refused().code
        );
    }
    #[test]
    fn historical_recovery_survives_eviction_without_lending_current_authority() {
        let fixture = super::super::tests::Fixture::new();
        let prior = completed(generation(1, "ready-observed"));
        state::write(&fixture.0.join(FILE), &prior).unwrap();
        for number in 1..=12 {
            restore_history::retain(&fixture.0, &generation(number, "stopped-data-retained"))
                .unwrap();
        }
        let current = generation(13, "ready-observed");
        assert!(
            restore_history::completed_for_recovery(
                &fixture.0,
                &current,
                prior.complete_sha256.as_deref().unwrap(),
            )
            .unwrap()
            .is_none()
        );
        let before = fs::read(fixture.0.join(FILE)).unwrap();
        require_historical_recovery(&fixture.0, &current).unwrap();
        assert!(!current_completion(&fixture.0, &current).unwrap());
        assert_eq!(fs::read(fixture.0.join(FILE)).unwrap(), before);
        let stopped = generation(13, "stopped-data-retained");
        state::write(&fixture.0.join("state.json"), &stopped).unwrap();
        assert!(retained(&fixture.0, &stopped).is_err());
        assert_eq!(fs::read(fixture.0.join(FILE)).unwrap(), before);
    }
    #[test]
    fn evicted_historical_recovery_requires_valid_retired_original_and_newer_history() {
        let fixture = super::super::tests::Fixture::new();
        let prior = completed(generation(1, "ready-observed"));
        let current = generation(13, "ready-observed");
        state::write(&fixture.0.join(FILE), &prior).unwrap();
        assert!(require_historical_recovery(&fixture.0, &current).is_err());
        restore_history::retain(&fixture.0, &generation(2, "stopped-data-retained")).unwrap();
        assert!(require_historical_recovery(&fixture.0, &current).is_err());
        for number in 3..=12 {
            restore_history::retain(&fixture.0, &generation(number, "stopped-data-retained"))
                .unwrap();
        }
        for case in 0..7 {
            let mut bad = completed(generation(1, "ready-observed"));
            match case {
                0 => bad.complete_sha256 = None,
                1 => bad.complete_sha256 = Some("invalid".into()),
                2 => bad.listeners_retired = false,
                3 => bad.original_sha256 = "0".repeat(64),
                4 => {
                    bad.original.owner = "0".repeat(32);
                    bad.original_sha256 = digest(&bad.original).unwrap();
                }
                5 => bad.boot.clear(),
                6 => bad = completed(current.clone()),
                _ => unreachable!(),
            }
            state::write(&fixture.0.join(FILE), &bad).unwrap();
            let before = fs::read(fixture.0.join(FILE)).unwrap();
            assert!(require_historical_recovery(&fixture.0, &current).is_err());
            assert_eq!(fs::read(fixture.0.join(FILE)).unwrap(), before);
        }
        state::write(&fixture.0.join(FILE), &prior).unwrap();
        state::write(&fixture.0.join("live-owner-cleanup.pending"), &json!({})).unwrap();
        assert!(require_historical_recovery(&fixture.0, &current).is_err());
    }
    #[test]
    fn repeated_recovery_does_not_depend_on_evicted_restore_history_or_grow_archives() {
        let fixture = super::super::tests::Fixture::new();
        for cycle in 0..20u64 {
            let original = generation(cycle * 20 + 1, "ready-observed");
            let prior = completed(original.clone());
            state::write(&fixture.0.join(FILE), &prior).unwrap();
            // More ordinary restore generations than the eight-entry window:
            // the exact old completed recovery is intentionally no longer kept.
            for offset in 1..=12 {
                restore_history::retain(
                    &fixture.0,
                    &generation(cycle * 20 + offset, "stopped-data-retained"),
                )
                .unwrap();
            }
            let current = generation(cycle * 20 + 14, "ready-observed");
            assert!(
                restore_history::completed_for_recovery(
                    &fixture.0,
                    &current,
                    prior.complete_sha256.as_deref().unwrap()
                )
                .unwrap()
                .is_none()
            );
            archive_prior(&fixture.0, &current, &digest(&current).unwrap()).unwrap();
            assert!(!fixture.0.join(FILE).exists());
            let kept: Intent =
                state::read(&fixture.0.join("live-owner-cleanup-previous.json")).unwrap();
            assert_eq!(kept.original_sha256, prior.original_sha256);
            assert_eq!(
                fs::read_dir(&fixture.0)
                    .unwrap()
                    .filter_map(Result::ok)
                    .filter(|entry| entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| name.starts_with("live-owner-cleanup-")))
                    .count(),
                1
            );
        }
    }
    #[test]
    fn incomplete_or_foreign_previous_proof_cannot_be_replaced() {
        let fixture = super::super::tests::Fixture::new();
        let current = generation(3, "ready-observed");
        restore_history::retain(&fixture.0, &generation(1, "stopped-data-retained")).unwrap();
        let mut prior = completed(generation(1, "ready-observed"));
        prior.complete_sha256 = None;
        state::write(&fixture.0.join(FILE), &prior).unwrap();
        let bytes = fs::read(fixture.0.join(FILE)).unwrap();
        assert!(archive_prior(&fixture.0, &current, &digest(&current).unwrap()).is_err());
        assert_eq!(fs::read(fixture.0.join(FILE)).unwrap(), bytes);
        prior = completed(generation(1, "ready-observed"));
        state::write(&fixture.0.join(FILE), &prior).unwrap();
        let mut foreign = completed(generation(1, "ready-observed"));
        foreign.original.owner = "1".repeat(32);
        foreign.original_sha256 = digest(&foreign.original).unwrap();
        state::write(
            &fixture.0.join("live-owner-cleanup-previous.json"),
            &foreign,
        )
        .unwrap();
        assert!(archive_prior(&fixture.0, &current, &digest(&current).unwrap()).is_err());
        assert!(fixture.0.join(FILE).exists());
    }
}
