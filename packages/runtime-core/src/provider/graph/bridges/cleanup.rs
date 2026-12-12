//! Retained bridge selection survives registry release and graph archival.
use super::*;
pub(crate) mod normalization;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    version: u8,
    owner: String,
    boot: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_boot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    predecessor_owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    predecessor_absence: Option<AbsentPredecessor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    predecessor_exit: Option<ExitedPredecessor>,
    run: String,
    plan: String,
    capacity: u8,
    serial: u64,
    selected: BTreeMap<u8, Selected>,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AbsentPredecessor {
    selection_sha256: String,
    previous_boot: String,
    control_root: PathBuf,
}

/// The run's relay owner exited cleanly with its foreground owner (HACK-2711):
/// that managed exit unlinked both publication paths and left the operation
/// lock, so no pinned endpoint remains to fingerprint. Bound to the exact dead
/// foreground process and the earlier boot through the receipt's process-derived
/// control root; there is nothing of it left to retire.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExitedPredecessor {
    previous_boot: String,
    control_root: PathBuf,
    process: crate::provider::identity::ProcessIdentity,
    witness_sha256: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selected {
    assignment: Assignment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    helper: Option<relay::CleanupEvidence>,
}

fn strict_store(candidate: &Candidate, engine: &Engine<'_>) -> Result<Store, CandidateError> {
    let directory = root(candidate);
    match fs::symlink_metadata(directory.join("state.pending")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(invalid()),
    }
    // An enabled pool's lost registry is unknown, not evidence of an empty pool.
    if let Some(intent) = engine.guest().bridge_intent() {
        state::check_private_directory(&directory)?;
        let store: Store = state::read_bounded(&directory.join("state.json"), 65536)?;
        validate(&store, engine.guest().incarnation(), intent.slots)?;
        return Ok(store);
    }
    load_store(candidate, engine, false)
}

/// Observation under the caller's Engine lease. A missing enabled registry or
/// any retained reservation is uncertain, even when no listener can be reached.
pub(in crate::provider::graph) fn require_quiescent(
    candidate: &Candidate,
    engine: &Engine<'_>,
) -> Result<(), CandidateError> {
    if !strict_store(candidate, engine)?.slots.is_empty() {
        return Err(invalid());
    }
    Ok(())
}

fn validate_selection(
    engine: &Engine<'_>,
    receipt: &Receipt,
    selection: &Selection,
) -> Result<(), CandidateError> {
    validate_selection_recovery(engine, receipt, selection, None)
}
fn validate_selection_recovery(
    engine: &Engine<'_>,
    receipt: &Receipt,
    selection: &Selection,
    host_pin: Option<&super::super::host_pin_recovery::Witness>,
) -> Result<(), CandidateError> {
    validate_selection_with_absence(engine, receipt, selection, host_pin, None)
}
fn validate_selection_with_absence(
    engine: &Engine<'_>,
    receipt: &Receipt,
    selection: &Selection,
    host_pin: Option<&super::super::host_pin_recovery::Witness>,
    absence: Option<&super::super::absent_publication_cleanup::Selection>,
) -> Result<(), CandidateError> {
    let capacity = engine.guest().bridge_intent().map_or(0, |v| v.slots);
    if selection.version != 1
        || selection.owner != engine.guest().incarnation()
        || selection.boot != engine.guest().boot_id()
        || selection.run != receipt.run
        || selection.plan != receipt.plan_id
        || selection.capacity != capacity
    {
        return Err(invalid());
    }
    // A recorded earlier boot is admitted only while the pool still knows it as one
    // of its earlier boots (never the current one); `validate_bindings` then binds the
    // selection to exactly that boot.
    let previous = match &selection.previous_boot {
        Some(recorded) => {
            let candidate = engine.guest().candidate();
            let owner = crate::provider::state::Owner::load(candidate)?;
            crate::provider::boot_history::earlier_boots(candidate, &owner)?
                .into_iter()
                .find(|boot| boot == recorded && boot != &selection.boot)
        }
        None => None,
    };
    validate_bindings(receipt, selection, previous.as_deref())?;
    if let Some(expected) = &selection.predecessor_owner {
        if predecessor_owner(
            receipt,
            selection.previous_boot.as_deref().ok_or_else(invalid)?,
            host_pin,
        )? != *expected
        {
            return Err(invalid());
        }
    }
    if let Some(expected) = &selection.predecessor_exit {
        if host_pin.is_some()
            || absence.is_some()
            || exited_predecessor(
                &engine.guest().candidate().state_root,
                receipt,
                selection.previous_boot.as_deref().ok_or_else(invalid)?,
                &expected.process,
            )? != *expected
        {
            return Err(invalid());
        }
    }
    match (&selection.predecessor_absence, absence) {
        (None, None) => {}
        (None, Some(witness))
            if !selection.selected.is_empty()
                && selection.predecessor_owner.is_none()
                && selection.previous_boot.as_deref() == Some(witness.previous_boot())
                && witness.matches_graph(receipt) => {}
        (Some(recorded), Some(witness))
            if recorded.selection_sha256 == witness.digest()?
                && recorded.previous_boot == witness.previous_boot()
                && selection.previous_boot.as_deref() == Some(witness.previous_boot())
                && recorded.control_root == witness.control_root()
                && witness.matches_graph(receipt)
                && selection.selected.is_empty()
                && selection.predecessor_owner.is_none()
                && pinned_predecessor_eligible(receipt) => {}
        _ => return Err(invalid()),
    }
    Ok(())
}

fn validate_bindings(
    receipt: &Receipt,
    selection: &Selection,
    previous_boot: Option<&str>,
) -> Result<(), CandidateError> {
    if let Some(previous) = &selection.previous_boot {
        if previous == &selection.boot
            || previous_boot != Some(previous.as_str())
            || (selection.selected.is_empty()
                && selection.predecessor_owner.is_none()
                && selection.predecessor_absence.is_none()
                && selection.predecessor_exit.is_none())
        {
            return Err(invalid());
        }
    }
    if selection.predecessor_owner.as_ref().is_some_and(|hash| {
        !hex(hash, 64)
            || selection.previous_boot.is_none()
            || !selection.selected.is_empty()
            || !pinned_predecessor_eligible(receipt)
    }) {
        return Err(invalid());
    }
    if selection.predecessor_exit.as_ref().is_some_and(|exit| {
        !hex(&exit.witness_sha256, 64)
            || selection.previous_boot.as_deref() != Some(exit.previous_boot.as_str())
            || selection.predecessor_owner.is_some()
            || selection.predecessor_absence.is_some()
            || !selection.selected.is_empty()
            || !pinned_predecessor_eligible(receipt)
            || receipt
                .relay_startup
                .as_ref()
                .is_none_or(|startup| startup.control_root != exit.control_root)
    }) {
        return Err(invalid());
    }
    if selection
        .predecessor_absence
        .as_ref()
        .is_some_and(|absence| {
            !hex(&absence.selection_sha256, 64)
                || absence.previous_boot != selection.previous_boot.as_deref().unwrap_or_default()
                || receipt
                    .relay_startup
                    .as_ref()
                    .is_none_or(|startup| startup.control_root != absence.control_root)
                || selection.predecessor_owner.is_some()
                || selection.predecessor_exit.is_some()
                || !selection.selected.is_empty()
                || !pinned_predecessor_eligible(receipt)
        })
    {
        return Err(invalid());
    }
    let store = Store {
        version: 1,
        owner: selection.owner.clone(),
        next_launch_serial: selection.serial,
        slots: selection
            .selected
            .iter()
            .map(|(slot, v)| (*slot, v.assignment.clone()))
            .collect(),
    };
    validate(&store, &selection.owner, selection.capacity)?;
    for selected in selection.selected.values() {
        let a = &selected.assignment;
        if a.run != receipt.run
            || a.boot_id != *selection.previous_boot.as_ref().unwrap_or(&selection.boot)
            || a.phase != "running"
            || match (&selection.previous_boot, &selected.helper) {
                (None, Some(helper)) => !helper.valid(),
                (Some(_), None) => false,
                _ => true,
            }
            || !receipt
                .resources
                .get(&format!("container:{}", a.service))
                .is_some_and(|r| r.id.as_deref() == Some(a.container_id.as_str()))
            || !receipt
                .resources
                .values()
                .any(|r| r.kind == Kind::Network && r.id.as_deref() == Some(a.network_id.as_str()))
        {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(crate) fn capture(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
) -> Result<Selection, CandidateError> {
    let store = strict_store(candidate, engine)?;
    let mut selected = BTreeMap::new();
    for (slot, a) in store.slots.iter().filter(|(_, a)| a.run == receipt.run) {
        if a.phase != "running" {
            return Err(invalid());
        }
        let helper = relay::capture_cleanup(engine, *slot, a)?;
        selected.insert(
            *slot,
            Selected {
                assignment: a.clone(),
                helper: Some(helper),
            },
        );
    }
    finish_capture(engine, receipt, store.next_launch_serial, selected)
}

fn finish_capture(
    engine: &Engine<'_>,
    receipt: &Receipt,
    serial: u64,
    selected: BTreeMap<u8, Selected>,
) -> Result<Selection, CandidateError> {
    let selection = Selection {
        version: 1,
        owner: engine.guest().incarnation().into(),
        boot: engine.guest().boot_id().into(),
        previous_boot: None,
        predecessor_owner: None,
        predecessor_absence: None,
        predecessor_exit: None,
        run: receipt.run.clone(),
        plan: receipt.plan_id.clone(),
        capacity: engine.guest().bridge_intent().map_or(0, |v| v.slots),
        serial,
        selected,
    };
    validate_selection(engine, receipt, &selection)?;
    Ok(selection)
}

// Complete every read in a chunk before returning its first error in slot order.
// No worker may stop a relay, release a slot, or write enrollment evidence.
fn observe_slots<T: Sync, R: Send>(
    parallel: bool,
    slots: &[T],
    observe: impl Fn(&T) -> Result<R, CandidateError> + Sync,
) -> Result<Vec<R>, CandidateError> {
    let mut results = Vec::with_capacity(slots.len());
    // A thread-local test provider must never fall through to the real guest.
    // run_scoped_batch executes a single item inline.
    let width = if parallel {
        crate::project::execution::MAX_WAVE_CONCURRENCY
    } else {
        1
    };
    for chunk in slots.chunks(width) {
        for result in super::super::run_scoped_batch(
            "bridge-cleanup-observe",
            chunk,
            |_| Err(invalid()),
            || Err(invalid()),
            &observe,
        ) {
            results.push(result?);
        }
    }
    Ok(results)
}

/// A complete live capture proves the retirement check's running case and
/// additionally pins the listener descriptor. This fast path cannot certify an
/// exit. Discard the entire batch on a partial stop or a request for inspection.
fn live_snapshot(
    parallel: bool,
    store: &Store,
    receipt: &Receipt,
    boot: &str,
    probe: impl Fn(u8, &Assignment) -> Result<Option<relay::CleanupEvidence>, CandidateError> + Sync,
    reread: impl FnOnce() -> Result<Store, CandidateError>,
) -> Result<Option<BTreeMap<u8, Selected>>, CandidateError> {
    let mut slots = Vec::new();
    for (&slot, a) in store.slots.iter().filter(|(_, a)| a.run == receipt.run) {
        if a.phase != "running"
            || a.relay
                .as_ref()
                .is_none_or(|r| r.transport != relay::Transport::ReservationV1)
        {
            return Ok(None);
        }
        validate_retirement_binding(receipt, boot, a)?;
        slots.push((slot, a));
    }
    let helpers = observe_slots(parallel, &slots, |&(slot, a)| probe(slot, a))?;
    if reread()? != *store {
        return Err(invalid());
    }
    let mut selected = BTreeMap::new();
    for ((slot, a), helper) in slots.into_iter().zip(helpers) {
        let Some(helper) = helper else {
            return Ok(None);
        };
        selected.insert(
            slot,
            Selected {
                assignment: a.clone(),
                helper: Some(helper),
            },
        );
    }
    Ok(Some(selected))
}

/// Called only before initial enrollment, under one engine mutation lease.
/// Never carry a live proof across a changed registry or a retirement effect.
/// Resume and recovery continue to use a strict, fresh capture.
pub(crate) fn capture_for_cleanup(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
) -> Result<Selection, CandidateError> {
    let store = strict_store(candidate, engine)?;
    let snapshot = live_snapshot(
        !engine.is_thread_local_fixture(),
        &store,
        receipt,
        engine.guest().boot_id(),
        |slot, a| relay::probe_cleanup(engine, slot, a),
        || strict_store(candidate, engine),
    )?;
    if let Some(selected) = snapshot {
        return finish_capture(engine, receipt, store.next_launch_serial, selected);
    }
    retire_exited_for_cleanup(candidate, engine, receipt, store)?;
    capture(candidate, engine, receipt)
}

// A completed guest relay has no live process/socket identity to capture. Retire
// only that exact current-boot reservation through the ordinary per-slot stop
// path before enrolling graph cleanup; surviving relays still require capture.
// A partial stop remains in the registry and can be resumed on the next call,
// but a missing allocation is sufficient only after the host committed stopped.
fn retire_exited_for_cleanup(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
    mut store: Store,
) -> Result<(), CandidateError> {
    let selected = retirement_targets(&store, receipt, engine.guest().boot_id(), |slot, a| {
        if a.phase != "running" {
            match relay::retirement_absence(engine, slot, a)? {
                "absent" => return Ok("absent".into()),
                "present" => {}
                _ => return Err(invalid()),
            }
        }
        relay::operate(engine, slot, a, "inspect-retirement", None)
    })?;
    for (slot, expected) in selected {
        require_exact_retirement_target(&store, slot, &expected)?;
        stop_slot(candidate, engine, &mut store, slot)?;
        store.slots.remove(&slot);
        save(candidate, &store)?;
    }
    Ok(())
}

fn require_exact_retirement_target(
    store: &Store,
    slot: u8,
    expected: &Assignment,
) -> Result<(), CandidateError> {
    if store.slots.get(&slot) == Some(expected) {
        Ok(())
    } else {
        Err(error(
            "bridge_reservation_changed",
            "The selected reservation changed before cleanup; nothing was released.",
        ))
    }
}

fn validate_retirement_binding(
    receipt: &Receipt,
    boot: &str,
    a: &Assignment,
) -> Result<(), CandidateError> {
    if a.boot_id != boot
        || !receipt
            .resources
            .get(&format!("container:{}", a.service))
            .is_some_and(|r| {
                r.kind == Kind::Container
                    && r.key == a.service
                    && r.id.as_deref() == Some(a.container_id.as_str())
            })
        || !receipt
            .resources
            .values()
            .any(|r| r.kind == Kind::Network && r.id.as_deref() == Some(a.network_id.as_str()))
    {
        return Err(invalid());
    }
    Ok(())
}

fn retirement_targets(
    store: &Store,
    receipt: &Receipt,
    boot: &str,
    mut observe: impl FnMut(u8, &Assignment) -> Result<String, CandidateError>,
) -> Result<Vec<(u8, Assignment)>, CandidateError> {
    let mut selected = Vec::new();
    for (slot, a) in store.slots.iter().filter(|(_, a)| a.run == receipt.run) {
        if !matches!(a.phase.as_str(), "running" | "stopping" | "stopped") {
            continue;
        }
        // Legacy raw relays retain their existing live-capture path. This
        // recovery applies only to launch-fenced reservations.
        if a.relay
            .as_ref()
            .is_none_or(|relay| relay.transport != relay::Transport::ReservationV1)
        {
            continue;
        }
        validate_retirement_binding(receipt, boot, a)?;
        match (a.phase.as_str(), observe(*slot, a)?.as_str()) {
            (_, "exited") | ("stopped", "absent") => {
                selected.push((*slot, a.clone()));
            }
            ("running", "running") => {}
            _ => return Err(invalid()),
        }
    }
    Ok(selected)
}

// An empty ingress registry does not imply an empty host-dependency graph.
// Completed dependency startup may use the same exact dead-publication proof;
// pending startup never obtains cleanup authority from an empty registry.
fn pinned_predecessor_eligible(receipt: &Receipt) -> bool {
    receipt.relay_startup.as_ref().is_some_and(|startup| {
        startup.valid(receipt)
            && startup.services.values().all(|service| {
                matches!(
                    service.phase,
                    super::super::startup::Phase::Released
                        | super::super::startup::Phase::Completed
                )
            })
    })
}

/// Whether a cross-boot dead-owner recovery of `receipt` can prove its dead relay
/// owner, as far as host files show (HACK-2731): the host bridge registry records
/// a slot for the run, so its routes prove it, or the run's relay startup settled,
/// which a selection without routes needs for either predecessor proof
/// ([`select_predecessor`]). Presentation only (`graph foreground-owner`): read
/// without a lease or the guest. An unreadable registry, one of another version,
/// or one another pool owner wrote (`owner`, the pool's owner token, which the
/// recovery's registry check also requires) counts as no slot, and the recovery
/// revalidates everything itself.
pub(crate) fn relay_owner_provable(candidate: &Candidate, owner: &str, receipt: &Receipt) -> bool {
    pinned_predecessor_eligible(receipt) || run_holds_slot(candidate, owner, &receipt.run)
}

/// Whether the cross-boot recovery of a stop interrupted inside its enrolled relay
/// cleanup, in `old_boot`, can prove the dead relay owner, as far as host files show
/// (HACK-2746, HACK-2757). While the bridge registry still records the run's slots,
/// `capture_previous_boot` selects them. Otherwise it reads the selection the
/// cleanup persisted (`relay-cleanup-bridges.json`) and accepts it only as
/// [`interrupted_selection_admits`] does here; an empty one then needs a settled
/// relay startup. Presentation only (`graph foreground-owner`): read without a lease
/// or the guest; an unreadable or foreign file counts as no proof, and the recovery
/// revalidates everything itself.
pub(crate) fn interrupted_stop_provable(
    candidate: &Candidate,
    graph_root: &std::path::Path,
    owner: &crate::provider::state::Owner,
    receipt: &Receipt,
    old_boot: &str,
) -> bool {
    if run_holds_slot(candidate, &owner.token, &receipt.run) {
        return true;
    }
    let Ok(prior) =
        selection_path(graph_root).and_then(|path| state::read_bounded::<Selection>(&path, 65536))
    else {
        return false;
    };
    let path = root(candidate).join("state.json");
    let serial = match state::read_bounded::<Store>(&path, 65536) {
        Ok(store) if store.version == 1 && store.owner == owner.token => store.next_launch_serial,
        // A pool without the bridge registry reads it as empty (`load_store`).
        Err(_) if owner.application_bridge.is_none() && !path.exists() => 0,
        _ => return false,
    };
    interrupted_selection_admits(
        &prior,
        receipt,
        &owner.token,
        old_boot,
        owner.application_bridge.map_or(0, |intent| intent.slots),
        serial,
    )
}

/// The checks `capture_previous_boot` applies to the persisted selection of an
/// interrupted enrolled cleanup (`pending_interrupted`): this pool owner, captured
/// in `old_boot` with no earlier boot or predecessor proof of its own, this run and
/// plan, this bridge capacity, a serial the registry has reached, and bindings that
/// [`validate_bindings`] accepts (route assignments running on that boot). An
/// empty one also needs a settled relay startup, which its predecessor proof
/// requires ([`select_predecessor`]).
fn interrupted_selection_admits(
    prior: &Selection,
    receipt: &Receipt,
    owner: &str,
    old_boot: &str,
    capacity: u8,
    serial: u64,
) -> bool {
    prior.version == 1
        && prior.owner == owner
        && prior.boot == old_boot
        && prior.previous_boot.is_none()
        && prior.predecessor_owner.is_none()
        && prior.predecessor_absence.is_none()
        && prior.predecessor_exit.is_none()
        && prior.run == receipt.run
        && prior.plan == receipt.plan_id
        && prior.capacity == capacity
        && prior.serial <= serial
        && validate_bindings(receipt, prior, None).is_ok()
        && (!prior.selected.is_empty() || pinned_predecessor_eligible(receipt))
}

fn run_holds_slot(candidate: &Candidate, owner: &str, run: &str) -> bool {
    state::read_bounded::<Store>(&root(candidate).join("state.json"), 65536).is_ok_and(|store| {
        store.version == 1
            && store.owner == owner
            && store.slots.values().any(|slot| slot.run == run)
    })
}

fn predecessor_owner(
    receipt: &Receipt,
    previous: &str,
    host_pin: Option<&super::super::host_pin_recovery::Witness>,
) -> Result<String, CandidateError> {
    let startup = receipt
        .relay_startup
        .as_ref()
        .filter(|_| pinned_predecessor_eligible(receipt))
        .ok_or_else(invalid)?;
    let context = super::super::host_relay::context(&receipt.owner, previous)?;
    let pin = if let Some(selected) = host_pin {
        if !selected.matches_graph(receipt) || selected.control_root() != startup.control_root {
            return Err(invalid());
        }
        let pin = crate::provider::relay_owner::publication::PinnedEndpoint::load_legacy_recovery(
            &startup.control_root,
            context,
            selected.rebind(),
            selected.host_boot_micros(),
        )?;
        if &pin.legacy_summary() != selected.control() {
            return Err(invalid());
        }
        pin
    } else {
        let pin = crate::provider::relay_owner::publication::PinnedEndpoint::load(
            &startup.control_root,
            context,
        )?;
        pin.verify_dead()?;
        pin
    };
    Ok(pin
        .fingerprint()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn pending_interrupted(receipt: &Receipt, previous: &str) -> bool {
    receipt.phase == "cleanup-intent"
        && receipt.relay_cleanup.as_ref().is_some_and(|marker| {
            marker.valid()
                && marker.phase == super::super::cleanup_enrollment::Phase::Pending
                && super::super::host_relay::context(&receipt.owner, previous).is_ok_and(
                    |context| marker.runtime == context.runtime && marker.boot == context.boot,
                )
        })
}

/// The predecessor proof of a selection without routes: the pinned dead relay
/// endpoint when one is published (unchanged), else, without a host pin, the
/// clean exit of the dead foreground owner's relay. HACK-2711 (real VM): a run
/// with no published port whose owner unwound after its VM died left only the
/// relay operation lock, so the pinned proof refused with `relay_owner_refused`.
/// The pinned refusal stands when the exit cannot be proved either.
fn select_predecessor(
    candidate: &Candidate,
    selection: &mut Selection,
    receipt: &Receipt,
    previous: &str,
    host_pin: Option<&super::super::host_pin_recovery::Witness>,
    dead_owner: Option<&crate::provider::identity::ProcessIdentity>,
) -> Result<(), CandidateError> {
    match predecessor_owner(receipt, previous, host_pin) {
        Ok(fingerprint) => {
            selection.predecessor_owner = Some(fingerprint);
            Ok(())
        }
        Err(pinned) => {
            let (None, Some(process)) = (host_pin, dead_owner) else {
                return Err(pinned);
            };
            let exit = exited_predecessor(&candidate.state_root, receipt, previous, process)
                .map_err(|_| pinned)?;
            selection.predecessor_exit = Some(exit);
            Ok(())
        }
    }
}

/// Observe the clean exit of the relay owner that `process` ran for this run in
/// `previous`. The receipt's control root must be the one that exact process
/// derived for that boot (`startup::process_control_root`), and the publication
/// there must be absent, its lock left and the process dead
/// (`dead::CleanupWitness`). Every validation of the selection repeats this.
fn exited_predecessor(
    state_root: &std::path::Path,
    receipt: &Receipt,
    previous: &str,
    process: &crate::provider::identity::ProcessIdentity,
) -> Result<ExitedPredecessor, CandidateError> {
    let startup = receipt
        .relay_startup
        .as_ref()
        .filter(|_| pinned_predecessor_eligible(receipt))
        .ok_or_else(invalid)?;
    let expected = super::super::startup::process_control_root(
        state_root,
        &receipt.owner,
        previous,
        &receipt.run,
        process,
    )?;
    if expected != startup.control_root {
        return Err(invalid());
    }
    let witness = crate::provider::relay_owner::publication::dead::CleanupWitness::acquire(
        &startup.control_root,
        super::super::host_relay::context(&receipt.owner, previous)?,
        process,
    )?;
    if witness.present_selection().is_some() {
        return Err(invalid());
    }
    witness.verify()?;
    Ok(ExitedPredecessor {
        previous_boot: previous.into(),
        control_root: startup.control_root.clone(),
        process: process.clone(),
        witness_sha256: witness.selection_sha256()?,
    })
}

/// Explicit dead-owner recovery only: guest helper absence follows the audited
/// boot transition since the run's earlier boot (guest tmpfs does not survive any
/// reboot), never a fabricated live-helper observation.
///
/// `dead_owner` is the exact dead foreground process whose publication lock the
/// caller holds. A selection without routes then also accepts that process's
/// cleanly exited relay owner ([`ExitedPredecessor`]) when no pinned predecessor
/// endpoint is left to fingerprint.
pub(crate) fn capture_previous_boot(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
    previous: &str,
    host_pin: Option<&super::super::host_pin_recovery::Witness>,
    dead_owner: Option<&crate::provider::identity::ProcessIdentity>,
) -> Result<Selection, CandidateError> {
    let store = strict_store(candidate, engine)?;
    let mut selection = Selection {
        version: 1,
        owner: engine.guest().incarnation().into(),
        boot: engine.guest().boot_id().into(),
        previous_boot: Some(previous.into()),
        predecessor_owner: None,
        predecessor_absence: None,
        predecessor_exit: None,
        run: receipt.run.clone(),
        plan: receipt.plan_id.clone(),
        capacity: engine.guest().bridge_intent().map_or(0, |v| v.slots),
        serial: store.next_launch_serial,
        selected: store
            .slots
            .into_iter()
            .filter(|(_, a)| a.run == receipt.run)
            .map(|(slot, assignment)| {
                (
                    slot,
                    Selected {
                        assignment,
                        helper: None,
                    },
                )
            })
            .collect(),
    };
    if selection.selected.is_empty() {
        let interrupted = pending_interrupted(receipt, previous);
        if interrupted {
            let root = super::super::directory(candidate, &receipt.run)?;
            let prior: Selection = state::read_bounded(&selection_path(&root)?, 65536)?;
            if prior.version != 1
                || prior.owner != selection.owner
                || prior.boot != previous
                || prior.previous_boot.is_some()
                || prior.predecessor_owner.is_some()
                || prior.predecessor_absence.is_some()
                || prior.predecessor_exit.is_some()
                || prior.run != selection.run
                || prior.plan != selection.plan
                || prior.capacity != selection.capacity
                || prior.serial > selection.serial
                || validate_bindings(receipt, &prior, None).is_err()
            {
                return Err(invalid());
            }
            if prior.selected.is_empty() {
                // Zero ingress is still an enrolled graph cleanup. The prior
                // empty sidecar alone cannot authorize it: require the exact
                // dead pinned predecessor from the run's earlier boot, or the
                // clean exit of that predecessor with the dead foreground owner.
                select_predecessor(
                    candidate,
                    &mut selection,
                    receipt,
                    previous,
                    host_pin,
                    dead_owner,
                )?;
            } else {
                selection.selected = prior
                    .selected
                    .into_iter()
                    .map(|(slot, selected)| {
                        (
                            slot,
                            Selected {
                                assignment: selected.assignment,
                                helper: None,
                            },
                        )
                    })
                    .collect();
            }
        } else {
            select_predecessor(
                candidate,
                &mut selection,
                receipt,
                previous,
                host_pin,
                dead_owner,
            )?;
        }
    }
    validate_selection_recovery(engine, receipt, &selection, host_pin)?;
    Ok(selection)
}

/// A missing relay-control root has no Pin fingerprint. Select a distinct,
/// witness-bound predecessor only with the exact current bridge registry.
pub(crate) fn capture_previous_boot_absence(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
    witness: &super::super::absent_publication_cleanup::Selection,
) -> Result<Selection, CandidateError> {
    let store = strict_store(candidate, engine)?;
    let mut selection = Selection {
        version: 1,
        owner: engine.guest().incarnation().into(),
        boot: engine.guest().boot_id().into(),
        previous_boot: Some(witness.previous_boot().into()),
        predecessor_owner: None,
        predecessor_absence: None,
        predecessor_exit: None,
        run: receipt.run.clone(),
        plan: receipt.plan_id.clone(),
        capacity: engine
            .guest()
            .bridge_intent()
            .map_or(0, |value| value.slots),
        serial: store.next_launch_serial,
        selected: store
            .slots
            .into_iter()
            .filter(|(_, assignment)| assignment.run == receipt.run)
            .map(|(slot, assignment)| {
                (
                    slot,
                    Selected {
                        assignment,
                        helper: None,
                    },
                )
            })
            .collect(),
    };
    if selection.selected.is_empty() {
        selection.predecessor_absence = Some(AbsentPredecessor {
            selection_sha256: witness.digest()?,
            previous_boot: witness.previous_boot().into(),
            control_root: witness.control_root().to_path_buf(),
        });
    }
    validate_selection_with_absence(engine, receipt, &selection, None, Some(witness))?;
    Ok(selection)
}

/// Selection binds only this run's assignments. Independent sibling
/// allocations may advance the global serial without changing its authority.
pub(crate) fn scoped_absence_projection(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
    previous_boot: &str,
) -> Result<Value, CandidateError> {
    let store = strict_store(candidate, engine)?;
    let selected = store
        .slots
        .iter()
        .filter(|(_, assignment)| assignment.run == receipt.run)
        .collect::<BTreeMap<_, _>>();
    Ok(json!({
        "owner": engine.guest().incarnation(),
        "current_boot": engine.guest().boot_id(),
        "previous_boot": previous_boot,
        "run": receipt.run,
        "plan": receipt.plan_id,
        "capacity": engine.guest().bridge_intent().map_or(0, |value| value.slots),
        "selected": selected,
    }))
}

pub(crate) fn selection_absence_projection(selection: &Selection) -> Result<Value, CandidateError> {
    Ok(json!({
        "owner": selection.owner,
        "current_boot": selection.boot,
        "previous_boot": selection.previous_boot,
        "run": selection.run,
        "plan": selection.plan,
        "capacity": selection.capacity,
        "selected": selection.selected.iter()
            .map(|(slot, selected)| (slot, &selected.assignment))
            .collect::<BTreeMap<_, _>>(),
    }))
}

pub(crate) fn verify_remaining_absence(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
    selection: &Selection,
    witness: &super::super::absent_publication_cleanup::Selection,
) -> Result<(), CandidateError> {
    validate_selection_with_absence(engine, receipt, selection, None, Some(witness))?;
    let store = strict_store(candidate, engine)?;
    remaining_matches(&store, receipt, selection)
}

/// Pending recovery may resume only the exact remaining reservations. Released
/// slots may be absent; a replacement or new reservation is never adopted.
pub(crate) fn verify_remaining_recovery(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
    selection: &Selection,
    host_pin: Option<&super::super::host_pin_recovery::Witness>,
) -> Result<(), CandidateError> {
    validate_selection_recovery(engine, receipt, selection, host_pin)?;
    if selection.previous_boot.is_none() {
        return Ok(());
    }
    let store = strict_store(candidate, engine)?;
    remaining_matches(&store, receipt, selection)
}

/// Same-boot recovery must recheck the selected reservations before any release.
/// Removed slots may stay absent, but a reused slot or additional graph assignment
/// cannot inherit cleanup authority from the original selection.
pub(crate) fn verify_live_remaining(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
    selection: &Selection,
) -> Result<(), CandidateError> {
    validate_selection(engine, receipt, selection)?;
    let store = strict_store(candidate, engine)?;
    live_remaining_matches(&store, selection)
}

fn live_remaining_matches(store: &Store, selection: &Selection) -> Result<(), CandidateError> {
    if selection.previous_boot.is_some()
        || selection.predecessor_owner.is_some()
        || selection.predecessor_absence.is_some()
        || selection.predecessor_exit.is_some()
        || store.owner != selection.owner
        || store.next_launch_serial < selection.serial
    {
        return Err(invalid());
    }
    for (slot, assignment) in &store.slots {
        if assignment.run != selection.run && !selection.selected.contains_key(slot) {
            continue;
        }
        let expected = selection.selected.get(slot).ok_or_else(invalid)?;
        if !["running", "stopping", "stopped"].contains(&assignment.phase.as_str()) {
            return Err(invalid());
        }
        let mut observed = assignment.clone();
        observed.phase = expected.assignment.phase.clone();
        if observed != expected.assignment {
            return Err(invalid());
        }
    }
    Ok(())
}
fn remaining_matches(
    store: &Store,
    receipt: &Receipt,
    selection: &Selection,
) -> Result<(), CandidateError> {
    if store.next_launch_serial < selection.serial {
        return Err(invalid());
    }
    for (slot, assignment) in &store.slots {
        if assignment.run == receipt.run || selection.selected.contains_key(slot) {
            let expected = selection.selected.get(slot).ok_or_else(invalid)?;
            let mut observed = assignment.clone();
            if !["running", "stopped"].contains(&observed.phase.as_str()) {
                return Err(invalid());
            }
            observed.phase = expected.assignment.phase.clone();
            if observed != expected.assignment {
                return Err(invalid());
            }
        }
    }
    Ok(())
}

fn selection_path(root: &std::path::Path) -> Result<PathBuf, CandidateError> {
    state::check_private_directory(root)?;
    let path = root.join("relay-cleanup-bridges.json");
    match fs::symlink_metadata(path.with_extension("pending")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(path),
        _ => Err(invalid()),
    }
}

/// Same-generation interrupted cleanup, before its pre-effect sidecar is
/// replaced by the successor-boot selection. The caller must first validate
/// `current` with `capture_previous_boot`; this pure comparison cannot itself
/// prove the recorded predecessor fingerprint is a dead pinned endpoint.
pub(crate) fn interrupted_release(
    prior: &Selection,
    current: &Selection,
    receipt: &Receipt,
) -> bool {
    let exact_routes = if prior.selected.is_empty() {
        current.selected.is_empty()
            && (current
                .predecessor_owner
                .as_ref()
                .is_some_and(|hash| hex(hash, 64))
                || current.predecessor_exit.is_some())
            && pinned_predecessor_eligible(receipt)
    } else {
        current.predecessor_owner.is_none()
            && current.predecessor_exit.is_none()
            && prior.selected.len() == current.selected.len()
            && prior.selected.iter().all(|(slot, selected)| {
                current.selected.get(slot).is_some_and(|now| {
                    now.assignment == selected.assignment && now.helper.is_none()
                })
            })
    };
    pending_interrupted(receipt, &prior.boot)
        && prior.version == 1
        && current.version == 1
        && prior.owner == current.owner
        && current.owner == receipt.owner
        && prior.boot == current.previous_boot.as_deref().unwrap_or_default()
        && prior.previous_boot.is_none()
        && prior.predecessor_owner.is_none()
        && prior.predecessor_absence.is_none()
        && prior.predecessor_exit.is_none()
        && current.predecessor_absence.is_none()
        && prior.run == current.run
        && current.run == receipt.run
        && prior.plan == current.plan
        && current.plan == receipt.plan_id
        && prior.capacity == current.capacity
        && prior.serial <= current.serial
        && exact_routes
        && validate_bindings(receipt, prior, None).is_ok()
        && validate_bindings(receipt, current, Some(&prior.boot)).is_ok()
}

fn prior_generation(
    root: &std::path::Path,
    prior: &Selection,
    current: &Selection,
    stopped: Option<&Receipt>,
    receipt: &Receipt,
) -> bool {
    if interrupted_release(prior, current, receipt) {
        return true;
    }
    // A completed earlier generation with routes may have stopped in any boot before the
    // one the run died in: a run stopped in boot A and restored in boot B after the pool
    // restarted leaves A's sidecar (HACK-2456, seen on a real VM). What proves it complete
    // does not depend on its boot: every current route was launched after it, and the
    // restore history holds its stopped receipt with its containers absent and its bridges
    // retired (`stopped_prior_bindings`). It is never the live boot. An empty one has no
    // such proof, so it keeps the previous boot, as does the interrupted release above.
    let previous = current.previous_boot.as_deref().unwrap_or_default();
    let earlier = if prior.selected.is_empty() {
        prior.boot == previous
    } else {
        !previous.is_empty() && !prior.boot.is_empty() && prior.boot != current.boot
    };
    // A completed dead-owner recovery's own selection also records the boot it selected
    // from (`capture_previous_boot`). A run recovered, restored and stranded again leaves
    // it (HACK-2550, seen on a real VM). Only that recovery's retired intent, naming these
    // exact bridges for the stopped receipt, proves it complete; neither of its boots
    // may be the live one.
    let recovered = prior.previous_boot.is_some();
    prior.version == 1
        && prior.owner == current.owner
        && earlier
        && (!recovered
            || (!prior.selected.is_empty()
                && prior.previous_boot.as_deref() != Some(current.boot.as_str())))
        && prior.predecessor_owner.is_none()
        && prior.predecessor_absence.is_none()
        && prior.predecessor_exit.is_none()
        && prior.run == current.run
        && prior.plan == current.plan
        && prior.capacity == current.capacity
        && (if current.selected.is_empty() {
            never_published(receipt) || routeless_successor(prior, current)
        } else {
            current.selected.values().all(|selected| {
                selected
                    .assignment
                    .relay
                    .as_ref()
                    .is_some_and(|relay| relay.launch_serial > prior.serial)
            })
        })
        && (prior.selected.is_empty()
            || stopped.is_some_and(|receipt| {
                stopped_prior_bindings(root, prior, receipt)
                    && (!recovered
                        || super::super::dead_owner_cleanup::retired_prior_bridges(
                            root, receipt, prior,
                        )
                        .unwrap_or(false))
            }))
}

/// A run whose current generation never published, so no current route can order
/// it after the prior one: `started-observed` (with `--report-started`) comes before
/// any publication, because publishers and bridges start only from `ready-observed`
/// (`foreground/publishers.rs`, `bridges.rs`) and no phase returns from there to
/// `started-observed`. The prior generation must then still be proven complete on its
/// own: a routed prior by its stopped receipt in the restore history with its
/// containers absent and bridges retired (`stopped_prior_bindings`), an empty one by
/// naming the boot the run died in.
fn never_published(receipt: &Receipt) -> bool {
    receipt.phase == super::super::STARTED_OBSERVED
}

/// Neither generation holds a route (HACK-2711: a run with no published port, or
/// one whose start failed before it published), so no route needs ordering. The
/// empty prior names the boot the run died in (`earlier` above), and the
/// successor carries its own proof that the run's relay owner of that boot is
/// dead or exited. The prior was captured from the same registry no later
/// (`serial`), as in the interrupted release.
fn routeless_successor(prior: &Selection, current: &Selection) -> bool {
    prior.selected.is_empty()
        && current.selected.is_empty()
        && prior.serial <= current.serial
        && (current.predecessor_owner.is_some() || current.predecessor_exit.is_some())
}

fn stopped_prior_bindings(root: &std::path::Path, prior: &Selection, receipt: &Receipt) -> bool {
    let acknowledged =
        receipt.relay_cleanup.as_ref().is_some_and(|cleanup| {
            cleanup.phase() == super::super::cleanup_enrollment::Phase::Confirmed
        }) || super::super::dead_owner_cleanup::retired_prior_bridges(root, receipt, prior)
            .unwrap_or(false);
    acknowledged
        && validate_bindings(receipt, prior, prior.previous_boot.as_deref()).is_ok()
        && prior.selected.values().all(|selected| {
            let assignment = &selected.assignment;
            receipt
                .resources
                .get(&format!("container:{}", assignment.service))
                .is_some_and(|resource| resource.phase == "absent")
                && receipt.resources.values().any(|resource| {
                    resource.kind == Kind::Network
                        && resource.id.as_deref() == Some(assignment.network_id.as_str())
                        && resource.phase == "absent"
                })
        })
}

/// A completed selection from an earlier restored generation may precede every
/// currently reserved route. Capture its exact bytes in the recovery intent before
/// replacing the sidecar; a partial or changed selection remains a refusal.
pub(crate) fn capture_prior_generation(
    root: &std::path::Path,
    current: &Selection,
    receipt: &Receipt,
) -> Result<Option<Value>, CandidateError> {
    let path = selection_path(root)?;
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(state::io(error)),
        Ok(_) => {}
    }
    let prior: Selection = state::read_bounded(&path, 65536)?;
    let stopped = if prior.selected.is_empty() {
        None
    } else {
        super::super::restore_history::latest_for_bridge_recovery(root, receipt)?
    };
    if !prior_generation(root, &prior, current, stopped.as_ref(), receipt) {
        return Err(invalid());
    }
    serde_json::to_value(prior).map(Some).map_err(|_| invalid())
}

pub(crate) fn verify_recovery_file(
    root: &std::path::Path,
    current: &Selection,
    prior: Option<&Value>,
) -> Result<(), CandidateError> {
    let path = selection_path(root)?;
    let observed: Value = match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && prior.is_none() => {
            return Ok(());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(invalid()),
        Err(error) => return Err(state::io(error)),
        Ok(_) => state::read_bounded(&path, 65536)?,
    };
    let selected = serde_json::to_value(current).map_err(|_| invalid())?;
    if prior == Some(&observed) || observed == selected {
        Ok(())
    } else {
        Err(invalid())
    }
}

/// Call only after Coordinator::begin_graph admits a new operation and before effects.
/// Its lock prevents replacing evidence for an unfinished earlier operation.
pub(crate) fn persist(root: &std::path::Path, selection: &Selection) -> Result<(), CandidateError> {
    if serde_json::to_vec_pretty(selection)
        .map_err(|_| invalid())?
        .len()
        > 65536
    {
        return Err(invalid());
    }
    state::write(&selection_path(root)?, selection)
}

/// Recover selection publication only while the caller retains both the VM lease
/// and an Intent-phase Coordinator whose effect matches a freshly captured selection.
/// Interrupted bytes are retained as evidence, never promoted into effect authority.
pub(crate) fn recover_persist(
    root: &std::path::Path,
    selection: &Selection,
) -> Result<(), CandidateError> {
    // Match the actual pretty-encoded writer size before retaining or replacing files.
    if serde_json::to_vec_pretty(selection)
        .map_err(|_| invalid())?
        .len()
        > 65536
    {
        return Err(invalid());
    }
    journal::retain_file(
        root,
        "relay-cleanup-bridges.pending",
        "relay-cleanup-bridges-recovery",
        65536,
    )?;
    persist(root, selection)
}

pub(crate) fn read(
    engine: &Engine<'_>,
    receipt: &Receipt,
    root: &std::path::Path,
) -> Result<Selection, CandidateError> {
    read_recovery(engine, receipt, root, None)
}
pub(crate) fn read_recovery(
    engine: &Engine<'_>,
    receipt: &Receipt,
    root: &std::path::Path,
    host_pin: Option<&super::super::host_pin_recovery::Witness>,
) -> Result<Selection, CandidateError> {
    let selection = state::read_bounded(&selection_path(root)?, 65536)?;
    validate_selection_recovery(engine, receipt, &selection, host_pin)?;
    Ok(selection)
}
/// The bridge selection of a completed dead-owner recovery whose boot has since ended
/// (HACK-2550, seen on a real VM: its archive failed, then the pool booted again).
/// Such a selection was captured by that recovery (`capture_previous_boot`): it names
/// the boot it ran in and the boot it selected from, and no helper. It is admitted
/// in a later boot by the run's own evidence alone: this pool's incarnation, the
/// run, its plan and capacity, bindings that match the receipt, and neither boot
/// being the live one. The caller holds the completed intent that recorded it.
pub(crate) fn read_completed_recovery(
    engine: &Engine<'_>,
    receipt: &Receipt,
    root: &std::path::Path,
) -> Result<Selection, CandidateError> {
    let selection: Selection = state::read_bounded(&selection_path(root)?, 65536)?;
    admit_completed_selection(
        &selection,
        receipt,
        engine.guest().incarnation(),
        engine.guest().boot_id(),
        engine.guest().bridge_intent().map_or(0, |v| v.slots),
    )?;
    Ok(selection)
}

/// The checks of [`read_completed_recovery`] on plain values: the pool incarnation,
/// the live boot and the bridge capacity.
fn admit_completed_selection(
    selection: &Selection,
    receipt: &Receipt,
    incarnation: &str,
    current: &str,
    capacity: u8,
) -> Result<(), CandidateError> {
    let previous = selection.previous_boot.as_deref().ok_or_else(invalid)?;
    if selection.version != 1
        || selection.owner != incarnation
        || selection.boot.is_empty()
        || selection.boot == current
        || previous == current
        || selection.run != receipt.run
        || selection.plan != receipt.plan_id
        || selection.capacity != capacity
        || selection.predecessor_owner.is_some()
        || selection.predecessor_absence.is_some()
        || selection.predecessor_exit.is_some()
        || selection
            .selected
            .values()
            .any(|selected| selected.helper.is_some())
    {
        return Err(invalid());
    }
    validate_bindings(receipt, selection, Some(previous))
}

/// A completed recovery's bridges are retired in the current registry: no slot names
/// the run. Its helpers belonged to a boot that has ended.
pub(crate) fn verify_completed_recovery(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
) -> Result<(), CandidateError> {
    let store = strict_store(candidate, engine)?;
    if store.slots.values().any(|a| a.run == receipt.run) {
        return Err(invalid());
    }
    engine.guest().verify()
}

pub(crate) fn read_recovery_absence(
    engine: &Engine<'_>,
    receipt: &Receipt,
    root: &std::path::Path,
    witness: &super::super::absent_publication_cleanup::Selection,
) -> Result<Selection, CandidateError> {
    let selection = state::read_bounded(&selection_path(root)?, 65536)?;
    validate_selection_with_absence(engine, receipt, &selection, None, Some(witness))?;
    Ok(selection)
}

fn verify_selected_helpers(
    engine: &Engine<'_>,
    selection: &Selection,
) -> Result<(), CandidateError> {
    verify_helpers(
        !engine.is_thread_local_fixture(),
        selection,
        |slot, a, helper| relay::verify_cleanup(engine, slot, a, helper),
    )
}

fn verify_helpers(
    parallel: bool,
    selection: &Selection,
    verify: impl Fn(u8, &Assignment, &relay::CleanupEvidence) -> Result<(), CandidateError> + Sync,
) -> Result<(), CandidateError> {
    // A helper from an earlier boot needs no guest read and no worker.
    let slots = selection
        .selected
        .iter()
        .filter_map(|(&slot, selected)| {
            Some((slot, &selected.assignment, selected.helper.as_ref()?))
        })
        .collect::<Vec<_>>();
    observe_slots(parallel, &slots, |&(slot, a, helper)| {
        verify(slot, a, helper)
    })?;
    Ok(())
}

pub(crate) fn verify_recovery(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
    selection: &Selection,
    host_pin: Option<&super::super::host_pin_recovery::Witness>,
) -> Result<(), CandidateError> {
    validate_selection_recovery(engine, receipt, selection, host_pin)?;
    let store = strict_store(candidate, engine)?;
    if store.next_launch_serial < selection.serial
        || store.slots.values().any(|a| a.run == receipt.run)
    {
        return Err(invalid());
    }
    verify_selected_helpers(engine, selection)?;
    engine.guest().verify()?;
    Ok(())
}
pub(crate) fn verify_recovery_absence(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
    selection: &Selection,
    witness: &super::super::absent_publication_cleanup::Selection,
) -> Result<(), CandidateError> {
    validate_selection_with_absence(engine, receipt, selection, None, Some(witness))?;
    let store = strict_store(candidate, engine)?;
    if store.next_launch_serial < selection.serial
        || store
            .slots
            .values()
            .any(|assignment| assignment.run == receipt.run)
    {
        return Err(invalid());
    }
    verify_selected_helpers(engine, selection)?;
    engine.guest().verify()
}

#[cfg(test)]
pub(crate) fn verify(
    candidate: &Candidate,
    engine: &Engine<'_>,
    receipt: &Receipt,
    selection: &Selection,
) -> Result<(), CandidateError> {
    verify_recovery(candidate, engine, receipt, selection, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::graph::tests::Fixture;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn selection(serial: u64) -> Selection {
        Selection {
            version: 1,
            owner: "a".repeat(32),
            boot: "boot".into(),
            previous_boot: None,
            predecessor_owner: None,
            predecessor_absence: None,
            predecessor_exit: None,
            run: "b".repeat(32),
            plan: "c".repeat(64),
            capacity: 0,
            serial,
            selected: BTreeMap::new(),
        }
    }
    pub(super) fn live_selection() -> (Selection, Store) {
        let mut selected = selection(1);
        selected.boot = "11111111-1111-1111-1111-111111111111".into();
        selected.capacity = 3;
        let assignment = Assignment {
            loopback_port: None,
            reservation: "d".repeat(32),
            run: selected.run.clone(),
            service: "web".into(),
            generation: "e".repeat(64),
            container_id: "f".repeat(64),
            network_id: "1".repeat(64),
            boot_id: selected.boot.clone(),
            phase: "running".into(),
            relay: Some(relay::Relay {
                transport: relay::Transport::ReservationV1,
                launch_serial: 1,
                binary_sha256: "2".repeat(64),
                target_pid: 10,
                target_start: 10,
                port: 8080,
            }),
        };
        selected.selected.insert(
            0,
            Selected {
                assignment: assignment.clone(),
                helper: Some(
                    serde_json::from_value(json!({
                        "pid": 20, "start": 20, "executable_device": 1,
                        "executable_inode": 2, "socket_device": 1,
                        "socket_inode": 3, "kernel_socket_inode": 4
                    }))
                    .unwrap(),
                ),
            },
        );
        let store = Store {
            version: 1,
            owner: selected.owner.clone(),
            next_launch_serial: 1,
            slots: BTreeMap::from([(0, assignment)]),
        };
        (selected, store)
    }

    pub(super) fn receipt_for_assignment(selected: &Selection, assignment: &Assignment) -> Receipt {
        serde_json::from_value(json!({
            "version":1,
            "run":selected.run,
            "owner":selected.owner,
            "namespace":"3".repeat(64),
            "plan_id":selected.plan,
            "phase":"ready-observed",
            "readiness":{"web":"healthy"},
            "resources":{
                "container:web":{
                    "kind":"container","key":"web","name":"owned",
                    "id":assignment.container_id,"image":null,"phase":"started"
                },
                "network:default":{
                    "kind":"network","key":"default","name":"owned",
                    "id":assignment.network_id,"image":null,"phase":"created"
                }
            }
        }))
        .unwrap()
    }

    #[test]
    fn an_interrupted_selection_is_admitted_only_as_capture_previous_boot_admits_it() {
        // HACK-2757 (review of #1290): the advice for a Ctrl-C stop lost with its
        // VM names `hack down --recover` only for a persisted selection the
        // recovery's own capture accepts.
        let (selected, store) = live_selection();
        let assignment = store.slots[&0].clone();
        let receipt = receipt_for_assignment(&selected, &assignment);
        let boot = selected.boot.clone();
        let admits = |prior: &Selection| {
            interrupted_selection_admits(prior, &receipt, &selected.owner, &boot, 3, 1)
        };
        assert!(admits(&selected));
        let changed = |change: &dyn Fn(&mut Selection)| {
            let mut prior = selected.clone();
            change(&mut prior);
            admits(&prior)
        };
        assert!(!changed(&|prior| prior.owner = "9".repeat(32)));
        assert!(!changed(
            &|prior| prior.boot = "22222222-2222-2222-2222-222222222222".into()
        ));
        assert!(!changed(&|prior| prior.previous_boot = Some("0".repeat(8))));
        assert!(!changed(
            &|prior| prior.predecessor_owner = Some("4".repeat(64))
        ));
        assert!(!changed(&|prior| prior.run = "9".repeat(32)));
        assert!(!changed(&|prior| prior.plan = "9".repeat(64)));
        assert!(!changed(&|prior| prior.capacity = 4));
        assert!(!changed(&|prior| prior.serial = 2));
        // Route assignments must be running on that boot, with their helpers.
        assert!(!changed(&|prior| {
            prior.selected.get_mut(&0).unwrap().assignment.phase = "stopped".into()
        }));
        assert!(!changed(&|prior| {
            prior.selected.get_mut(&0).unwrap().assignment.boot_id = "other".into()
        }));
        assert!(!changed(&|prior| prior
            .selected
            .get_mut(&0)
            .unwrap()
            .helper = None));
        // An empty one needs a settled relay startup: this receipt has none.
        assert!(!changed(&|prior| prior.selected.clear()));
    }

    fn route_and_port() -> (Selection, Store) {
        let (mut expected, mut store) = live_selection();
        let mut port = expected.selected[&0].clone();
        port.assignment.loopback_port = Some(LoopbackPort {
            host_port: 8081,
            target: 8080,
        });
        port.assignment.reservation = "7".repeat(32);
        port.assignment.relay.as_mut().unwrap().launch_serial = 2;
        port.helper = Some(
            serde_json::from_value(json!({
                "pid": 21, "start": 21, "executable_device": 1,
                "executable_inode": 6, "socket_device": 1,
                "socket_inode": 7, "kernel_socket_inode": 8
            }))
            .unwrap(),
        );
        store.next_launch_serial = 2;
        store.slots.insert(1, port.assignment.clone());
        expected.serial = 2;
        expected.selected.insert(1, port);
        validate(&store, &expected.owner, expected.capacity).unwrap();
        (expected, store)
    }

    #[test]
    fn live_snapshot_pins_each_helper_once_under_the_same_registry() {
        use std::sync::Mutex;
        let (expected, mut store) = route_and_port();
        let receipt = receipt_for_assignment(&expected, &store.slots[&0]);
        let mut other = store.slots[&0].clone();
        other.run = "9".repeat(32);
        other.reservation = "8".repeat(32);
        other.relay.as_mut().unwrap().launch_serial = 3;
        store.slots.insert(2, other);
        store.next_launch_serial = 3;
        let seen = Mutex::new(Vec::new());
        let selected = live_snapshot(
            true,
            &store,
            &receipt,
            &expected.boot,
            |slot, assignment| {
                seen.lock().unwrap().push(slot);
                assert_eq!(*assignment, expected.selected[&slot].assignment);
                Ok(expected.selected[&slot].helper.clone())
            },
            || {
                let mut slots = seen.lock().unwrap().clone();
                slots.sort_unstable();
                assert_eq!(slots, [0, 1]);
                Ok(serde_json::from_value(serde_json::to_value(&store).unwrap()).unwrap())
            },
        )
        .unwrap()
        .unwrap();
        assert!(selected == expected.selected);
    }

    #[test]
    fn cleanup_observations_honor_the_fixture_thread_and_skip_earlier_boot_helpers() {
        let (mut selection, store) = route_and_port();
        let receipt = receipt_for_assignment(&selection, &store.slots[&0]);
        let owner = std::thread::current().id();
        let selected = live_snapshot(
            false,
            &store,
            &receipt,
            &selection.boot,
            |slot, _| {
                assert_eq!(std::thread::current().id(), owner);
                Ok(selection.selected[&slot].helper.clone())
            },
            || Ok(route_and_port().1),
        )
        .unwrap()
        .unwrap();
        assert!(selected == selection.selected);
        verify_helpers(false, &selection, |slot, a, helper| {
            assert_eq!(std::thread::current().id(), owner);
            assert_eq!(a, &store.slots[&slot]);
            assert_eq!(Some(helper), selection.selected[&slot].helper.as_ref());
            Ok(())
        })
        .unwrap();
        super::super::super::with_scoped_spawn_failure_at("bridge-cleanup-observe", 0, || {
            assert!(verify_helpers(true, &selection, |_, _, _| Ok(())).is_err());
        });
        selection.previous_boot = Some("22222222-2222-2222-2222-222222222222".into());
        for item in selection.selected.values_mut() {
            item.helper = None;
        }
        super::super::super::with_scoped_spawn_failure_at("bridge-cleanup-observe", 0, || {
            verify_helpers(true, &selection, |_, _, _| panic!("earlier boot")).unwrap();
        });
    }

    #[test]
    fn cleanup_verification_joins_siblings_and_reports_first_slot_error() {
        let (selection, _) = route_and_port();
        let complete = std::sync::atomic::AtomicU8::new(0);
        let failure = verify_helpers(true, &selection, |slot, _, _| {
            complete.fetch_or(1 << slot, std::sync::atomic::Ordering::Relaxed);
            Err(error(if slot == 0 { "first" } else { "second" }, "test"))
        })
        .unwrap_err();
        assert_eq!(complete.load(std::sync::atomic::Ordering::Relaxed), 3);
        assert_eq!(failure.code, "first");
    }

    #[test]
    fn live_snapshot_never_enrolls_a_partial_batch() {
        let (expected, mut store) = route_and_port();
        let receipt = receipt_for_assignment(&expected, &store.slots[&0]);
        let read = || Ok(route_and_port().1);
        // A canonical request for inspection can trigger the ordinary retirement
        // path. An error from a sibling still takes precedence over that hint.
        assert!(
            live_snapshot(
                true,
                &store,
                &receipt,
                &expected.boot,
                |slot, _| if slot == 0 {
                    Ok(None)
                } else {
                    Ok(expected.selected[&slot].helper.clone())
                },
                read,
            )
            .unwrap()
            .is_none()
        );
        assert!(
            live_snapshot(
                true,
                &store,
                &receipt,
                &expected.boot,
                |slot, _| if slot == 0 { Ok(None) } else { Err(invalid()) },
                read,
            )
            .is_err()
        );
        super::super::super::with_scoped_spawn_failure_at("bridge-cleanup-observe", 1, || {
            assert!(
                live_snapshot(
                    true,
                    &store,
                    &receipt,
                    &expected.boot,
                    |slot, _| Ok(expected.selected[&slot].helper.clone()),
                    read,
                )
                .is_err()
            );
        });
        for phase in ["stopping", "stopped", "starting"] {
            store.slots.get_mut(&1).unwrap().phase = phase.into();
            assert!(
                live_snapshot(
                    true,
                    &store,
                    &receipt,
                    &expected.boot,
                    |_, _| panic!("partial batch"),
                    read
                )
                .unwrap()
                .is_none()
            );
        }
        let a = store.slots.get_mut(&1).unwrap();
        a.phase = "running".into();
        a.relay.as_mut().unwrap().transport = relay::Transport::Raw;
        assert!(
            live_snapshot(
                true,
                &store,
                &receipt,
                &expected.boot,
                |_, _| panic!("raw relay"),
                read
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn live_snapshot_refuses_changed_assignments_serial_or_binding() {
        let (expected, store) = route_and_port();
        let mut receipt = receipt_for_assignment(&expected, &store.slots[&0]);
        let probe = |slot: u8, _: &Assignment| Ok(expected.selected[&slot].helper.clone());
        for field in 0..5 {
            let (_, mut changed) = route_and_port();
            match field {
                0 => changed.next_launch_serial += 1,
                1 => changed.slots.get_mut(&1).unwrap().reservation = "8".repeat(32),
                2 => changed.slots.get_mut(&0).unwrap().phase = "stopping".into(),
                3 => {
                    changed.slots.remove(&0);
                }
                _ => {
                    changed.slots.get_mut(&1).unwrap().boot_id =
                        "22222222-2222-2222-2222-222222222222".into()
                }
            }
            assert!(
                live_snapshot(true, &store, &receipt, &expected.boot, probe, || Ok(
                    changed
                ))
                .is_err()
            );
        }
        assert!(
            live_snapshot(true, &store, &receipt, &expected.boot, probe, || Err(
                invalid()
            ))
            .is_err()
        );
        receipt.resources.get_mut("container:web").unwrap().key = "changed".into();
        assert!(
            live_snapshot(
                true,
                &store,
                &receipt,
                &expected.boot,
                |_, _| panic!("wrong key"),
                || panic!()
            )
            .is_err()
        );
    }

    #[test]
    fn exited_current_run_relay_is_selected_before_live_bridge_capture() {
        let (selected, mut store) = live_selection();
        let assignment = store.slots[&0].clone();
        let receipt = receipt_for_assignment(&selected, &assignment);
        let mut foreign = assignment.clone();
        foreign.run = "9".repeat(32);
        foreign.service = "foreign".into();
        foreign.reservation = "8".repeat(32);
        foreign.relay.as_mut().unwrap().launch_serial = 2;
        store.next_launch_serial = 2;
        store.slots.insert(1, foreign.clone());
        let mut seen = Vec::new();
        let targets = retirement_targets(&store, &receipt, &selected.boot, |slot, _| {
            seen.push(slot);
            Ok("exited".into())
        })
        .unwrap();
        assert_eq!(seen, vec![0]);
        assert_eq!(targets, vec![(0, assignment.clone())]);
        assert_eq!(store.slots[&1], foreign);
        assert!(
            retirement_targets(&store, &receipt, &selected.boot, |_, _| {
                Ok("running".into())
            })
            .unwrap()
            .is_empty()
        );
        // An interrupted exact stop still needs fresh exit or fenced absence.
        store.slots.get_mut(&0).unwrap().phase = "stopping".into();
        assert_eq!(
            retirement_targets(&store, &receipt, &selected.boot, |_, _| {
                Ok("exited".into())
            })
            .unwrap()[0]
                .0,
            0
        );
        store.slots.get_mut(&0).unwrap().phase = "stopped".into();
        assert_eq!(
            retirement_targets(&store, &receipt, &selected.boot, |_, _| {
                Ok("absent".into())
            })
            .unwrap()[0]
                .0,
            0
        );
        store.slots.get_mut(&0).unwrap().phase = "stopping".into();
        assert!(
            retirement_targets(&store, &receipt, &selected.boot, |_, _| {
                Ok("absent".into())
            })
            .is_err()
        );
        for phase in ["stopping", "stopped"] {
            store.slots.get_mut(&0).unwrap().phase = phase.into();
            assert!(
                retirement_targets(&store, &receipt, &selected.boot, |_, _| {
                    Ok("running".into())
                })
                .is_err()
            );
            assert!(
                retirement_targets(&store, &receipt, &selected.boot, |_, _| { Err(invalid()) })
                    .is_err()
            );
        }
    }

    #[test]
    fn exited_relay_retirement_refuses_changed_identity_and_uncertain_observation() {
        for mutation in 0..4 {
            let (selected, mut store) = live_selection();
            let receipt = receipt_for_assignment(&selected, &store.slots[&0]);
            let assignment = store.slots.get_mut(&0).unwrap();
            match mutation {
                0 => assignment.boot_id = "22222222-2222-2222-2222-222222222222".into(),
                1 => assignment.container_id = "8".repeat(64),
                2 => assignment.network_id = "8".repeat(64),
                3 => assignment.service = "replaced".into(),
                _ => unreachable!(),
            }
            assert!(
                retirement_targets(&store, &receipt, &selected.boot, |_, _| {
                    Ok("exited".into())
                })
                .is_err(),
                "mutation {mutation}"
            );
        }
        let (selected, store) = live_selection();
        let receipt = receipt_for_assignment(&selected, &store.slots[&0]);
        let (_, mut legacy) = live_selection();
        legacy
            .slots
            .get_mut(&0)
            .unwrap()
            .relay
            .as_mut()
            .unwrap()
            .transport = relay::Transport::Raw;
        assert!(
            retirement_targets(&legacy, &receipt, &selected.boot, |_, _| {
                panic!("raw relay remains on its existing cleanup path")
            })
            .unwrap()
            .is_empty()
        );
        assert!(
            retirement_targets(&store, &receipt, &selected.boot, |_, _| { Err(invalid()) })
                .is_err()
        );
        assert!(
            retirement_targets(&store, &receipt, &selected.boot, |_, _| {
                Ok("unknown".into())
            })
            .is_err()
        );
        let expected = &store.slots[&0];
        assert!(require_exact_retirement_target(&store, 0, expected).is_ok());
        for mutation in 0..4 {
            let (_, mut replaced) = live_selection();
            let current = replaced.slots.get_mut(&0).unwrap();
            match mutation {
                0 => current.reservation = "8".repeat(32),
                1 => current.run = "8".repeat(32),
                2 => current.generation = "8".repeat(64),
                3 => current.relay.as_mut().unwrap().launch_serial += 1,
                _ => unreachable!(),
            }
            assert_eq!(
                require_exact_retirement_target(&replaced, 0, expected)
                    .unwrap_err()
                    .code,
                "bridge_reservation_changed",
                "mutation {mutation}"
            );
        }
    }

    #[test]
    fn same_boot_remaining_allows_cleanup_progress_without_selecting_siblings() {
        let (selected, mut store) = live_selection();
        let mut sibling = store.slots[&0].clone();
        sibling.run = "9".repeat(32);
        sibling.reservation = "8".repeat(32);
        sibling.relay.as_mut().unwrap().launch_serial = 2;
        store.next_launch_serial = 2;
        store.slots.insert(1, sibling.clone());
        for phase in ["running", "stopping", "stopped"] {
            store.slots.get_mut(&0).unwrap().phase = phase.into();
            assert!(live_remaining_matches(&store, &selected).is_ok());
        }
        store.slots.remove(&0);
        assert!(live_remaining_matches(&store, &selected).is_ok());
        assert_eq!(store.slots[&1], sibling);
    }

    #[test]
    fn same_boot_remaining_rejects_replaced_added_and_foreign_assignments() {
        for mutation in 0..12 {
            let (selected, mut store) = live_selection();
            match mutation {
                0 => store.slots.get_mut(&0).unwrap().reservation = "8".repeat(32),
                1 => store.slots.get_mut(&0).unwrap().generation = "8".repeat(64),
                2 => store.slots.get_mut(&0).unwrap().container_id = "8".repeat(64),
                3 => store.slots.get_mut(&0).unwrap().network_id = "8".repeat(64),
                4 => store.slots.get_mut(&0).unwrap().run = "8".repeat(32),
                5 => store.slots.get_mut(&0).unwrap().boot_id = "other-boot".into(),
                6 => store.slots.get_mut(&0).unwrap().phase = "starting".into(),
                7 => {
                    let extra = store.slots[&0].clone();
                    store.slots.insert(1, extra);
                }
                8 => store.owner = "8".repeat(32),
                9 => store.next_launch_serial = 0,
                10 => {
                    store
                        .slots
                        .get_mut(&0)
                        .unwrap()
                        .relay
                        .as_mut()
                        .unwrap()
                        .target_start += 1
                }
                11 => {
                    store
                        .slots
                        .get_mut(&0)
                        .unwrap()
                        .relay
                        .as_mut()
                        .unwrap()
                        .launch_serial += 1
                }
                _ => unreachable!(),
            }
            assert!(
                live_remaining_matches(&store, &selected).is_err(),
                "mutation {mutation}"
            );
        }
        let (mut selected, store) = live_selection();
        selected.previous_boot = Some("old-boot".into());
        assert!(live_remaining_matches(&store, &selected).is_err());
        selected.previous_boot = None;
        selected.predecessor_owner = Some("8".repeat(64));
        assert!(live_remaining_matches(&store, &selected).is_err());
    }

    #[test]
    fn prior_boot_selection_refuses_mixed_current_foreign_and_replaced_reservations() {
        let mut selection = selection(1);
        selection.boot = "22222222-2222-2222-2222-222222222222".into();
        let previous = "11111111-1111-1111-1111-111111111111";
        selection.previous_boot = Some(previous.into());
        selection.capacity = 2;
        let assignment = Assignment {
            loopback_port: None,
            reservation: "d".repeat(32),
            run: selection.run.clone(),
            service: "web".into(),
            generation: "e".repeat(64),
            container_id: "f".repeat(64),
            network_id: "1".repeat(64),
            boot_id: previous.into(),
            phase: "running".into(),
            relay: Some(relay::Relay {
                transport: relay::Transport::ReservationV1,
                launch_serial: 1,
                binary_sha256: "2".repeat(64),
                target_pid: 10,
                target_start: 10,
                port: 8080,
            }),
        };
        selection.selected.insert(
            0,
            Selected {
                assignment: assignment.clone(),
                helper: None,
            },
        );
        let receipt: Receipt = serde_json::from_value(json!({"version":1,"run":selection.run,"owner":selection.owner,"namespace":"3".repeat(64),"plan_id":selection.plan,"phase":"ready-observed","readiness":{"web":"healthy"},"resources":{
            "container:web":{"kind":"container","key":"web","name":"owned","id":assignment.container_id,"image":null,"phase":"started"},
            "network:default":{"kind":"network","key":"default","name":"owned","id":assignment.network_id,"image":null,"phase":"created"}
        }})).unwrap();
        assert!(validate_bindings(&receipt, &selection, Some(previous)).is_ok());
        for boot in [
            selection.boot.as_str(),
            "33333333-3333-3333-3333-333333333333",
        ] {
            let mut changed = selection.clone();
            changed.selected.get_mut(&0).unwrap().assignment.boot_id = boot.into();
            assert!(validate_bindings(&receipt, &changed, Some(previous)).is_err());
        }
        let mut mixed = selection.clone();
        let mut extra = assignment.clone();
        extra.service = "foreign".into();
        extra.reservation = "7".repeat(32);
        extra.boot_id = selection.boot.clone();
        extra.relay.as_mut().unwrap().launch_serial = 2;
        mixed.serial = 2;
        mixed.selected.insert(
            1,
            Selected {
                assignment: extra,
                helper: None,
            },
        );
        assert!(validate_bindings(&receipt, &mixed, Some(previous)).is_err());
        let mut changed_receipt = receipt.clone();
        changed_receipt
            .resources
            .get_mut("container:web")
            .unwrap()
            .id = Some("8".repeat(64));
        assert!(validate_bindings(&changed_receipt, &selection, Some(previous)).is_err());
        assert!(validate_bindings(&receipt, &selection, None).is_err());
        assert!(validate_bindings(&receipt, &selection, Some(&selection.boot)).is_err());
        let mut changed = selection.clone();
        changed.selected.get_mut(&0).unwrap().assignment.run = "9".repeat(32);
        assert!(validate_bindings(&receipt, &changed, Some(previous)).is_err());
        let mut store = Store {
            version: 1,
            owner: selection.owner.clone(),
            next_launch_serial: 1,
            slots: BTreeMap::from([(0, assignment)]),
        };
        assert!(remaining_matches(&store, &receipt, &selection).is_ok());
        store.slots.get_mut(&0).unwrap().reservation = "8".repeat(32);
        assert!(remaining_matches(&store, &receipt, &selection).is_err());
        store.slots.clear();
        assert!(remaining_matches(&store, &receipt, &selection).is_ok());
    }
    #[test]
    fn empty_prior_boot_requires_pinned_control_only_predecessor() {
        let mut selection = selection(0);
        selection.boot = "current".into();
        selection.previous_boot = Some("prior".into());
        let mut receipt: Receipt = serde_json::from_value(json!({"version":1,"run":selection.run,"owner":selection.owner,"namespace":"d".repeat(64),"plan_id":selection.plan,"phase":"ready-observed","readiness":{},"resources":{},"relay_startup":{"control_only":true,"guest_root":null,"control_root":"/private/owned","artifact":"e".repeat(64),"services":{}}})).unwrap();
        assert!(validate_bindings(&receipt, &selection, Some("prior")).is_err());
        selection.predecessor_owner = Some("f".repeat(64));
        assert!(validate_bindings(&receipt, &selection, Some("prior")).is_ok());
        assert!(validate_bindings(&receipt, &selection, Some("foreign")).is_err());
        assert!(validate_bindings(&receipt, &selection, Some("current")).is_err());
        receipt.relay_startup.as_mut().unwrap().control_only = false;
        assert!(validate_bindings(&receipt, &selection, Some("prior")).is_err());
        receipt.relay_startup = None;
        assert!(validate_bindings(&receipt, &selection, Some("prior")).is_err());
    }
    #[test]
    fn empty_prior_boot_accepts_completed_dependencies_but_not_unready_or_changed_proof() {
        let mut selection = selection(0);
        selection.boot = "current".into();
        selection.previous_boot = Some("prior".into());
        selection.predecessor_owner = Some("f".repeat(64));
        let mut receipt: Receipt = serde_json::from_value(json!({
            "version":1,"run":selection.run,"owner":selection.owner,"namespace":"d".repeat(64),"plan_id":selection.plan,
            "phase":"ready-observed","readiness":{"web":"healthy"},
            "resources":{"container:web":{"kind":"container","key":"web","name":"owned-web","id":"a".repeat(64),"image":"sha256:fixture","phase":"started"}},
            "relay_startup":{"guest_root":[1,2],"control_root":"/private/owned","artifact":"e".repeat(64),"services":{
                "web":{"generation":"a".repeat(32),"phase":"released","started_at":"2026-01-01T00:00:00Z",
                    "bindings":{"default":{"slot":0,"port":25252,"process":{"pid":9,"start":1,"port":25252}}}}
            }}
        })).unwrap();
        assert!(validate_bindings(&receipt, &selection, Some("prior")).is_ok());
        assert!(validate_bindings(&receipt, &selection, Some("foreign")).is_err());
        assert!(validate_bindings(&receipt, &selection, Some("current")).is_err());
        let mut missing = selection.clone();
        missing.predecessor_owner = None;
        assert!(validate_bindings(&receipt, &missing, Some("prior")).is_err());
        for phase in ["prepared", "provision_intent", "provisioned"] {
            let mut changed = serde_json::to_value(&receipt).unwrap();
            changed["relay_startup"]["services"]["web"]["phase"] = json!(phase);
            let changed: Receipt = serde_json::from_value(changed).unwrap();
            assert!(validate_bindings(&changed, &selection, Some("prior")).is_err());
        }
        receipt
            .relay_startup
            .as_mut()
            .unwrap()
            .services
            .get_mut("web")
            .unwrap()
            .bindings
            .get_mut("default")
            .unwrap()
            .port = 0;
        assert!(validate_bindings(&receipt, &selection, Some("prior")).is_err());
    }

    #[test]
    fn prior_generation_selection_is_retained_only_before_all_current_routes() {
        let fixture = Fixture::new();
        let mut current = selection(101);
        current.boot = "current".into();
        current.previous_boot = Some("prior".into());
        current.capacity = 1;
        current.selected.insert(
            0,
            Selected {
                assignment: Assignment {
                    loopback_port: None,
                    reservation: "d".repeat(32),
                    run: current.run.clone(),
                    service: "web".into(),
                    generation: "e".repeat(64),
                    container_id: "f".repeat(64),
                    network_id: "1".repeat(64),
                    boot_id: "prior".into(),
                    phase: "running".into(),
                    relay: Some(relay::Relay {
                        transport: relay::Transport::ReservationV1,
                        launch_serial: 100,
                        binary_sha256: "2".repeat(64),
                        target_pid: 10,
                        target_start: 10,
                        port: 8080,
                    }),
                },
                helper: None,
            },
        );
        let receipt: Receipt = serde_json::from_value(json!({
            "version":1,"run":current.run,"owner":current.owner,
            "namespace":"3".repeat(64),"plan_id":current.plan,
            "phase":"ready-observed","readiness":{},"resources":{}
        }))
        .unwrap();
        let mut prior = selection(99);
        prior.boot = "prior".into();
        prior.capacity = 1;
        let path = fixture.0.join("relay-cleanup-bridges.json");
        state::write(&path, &prior).unwrap();
        let captured = capture_prior_generation(&fixture.0, &current, &receipt)
            .unwrap()
            .unwrap();
        verify_recovery_file(&fixture.0, &current, Some(&captured)).unwrap();
        state::write(&path, &current).unwrap();
        verify_recovery_file(&fixture.0, &current, Some(&captured)).unwrap();

        prior.serial = 100;
        state::write(&path, &prior).unwrap();
        assert!(capture_prior_generation(&fixture.0, &current, &receipt).is_err());
        assert!(verify_recovery_file(&fixture.0, &current, Some(&captured)).is_err());
        prior.serial = 99;
        prior.boot = "foreign".into();
        state::write(&path, &prior).unwrap();
        assert!(capture_prior_generation(&fixture.0, &current, &receipt).is_err());
    }
    #[test]
    fn prior_routed_generation_requires_exact_latest_stopped_receipt() {
        let fixture = Fixture::new();
        let old_boot = "11111111-1111-1111-1111-111111111111";
        let new_boot = "22222222-2222-2222-2222-222222222222";
        let mut current = selection(2);
        current.boot = new_boot.into();
        current.previous_boot = Some(old_boot.into());
        current.capacity = 1;
        let assignment = Assignment {
            loopback_port: None,
            reservation: "d".repeat(32),
            run: current.run.clone(),
            service: "web".into(),
            generation: "e".repeat(64),
            container_id: "f".repeat(64),
            network_id: "1".repeat(64),
            boot_id: old_boot.into(),
            phase: "running".into(),
            relay: Some(relay::Relay {
                transport: relay::Transport::ReservationV1,
                launch_serial: 1,
                binary_sha256: "2".repeat(64),
                target_pid: 10,
                target_start: 10,
                port: 8080,
            }),
        };
        let mut prior = selection(1);
        prior.boot = old_boot.into();
        prior.capacity = 1;
        prior.selected.insert(
            0,
            Selected {
                assignment: assignment.clone(),
                helper: Some(
                    serde_json::from_value(json!({
                        "pid":10,"start":10,"executable_device":1,"executable_inode":1,
                        "socket_device":1,"socket_inode":1,"kernel_socket_inode":1
                    }))
                    .unwrap(),
                ),
            },
        );
        let mut newer = assignment.clone();
        newer.container_id = "a".repeat(64);
        newer.network_id = "b".repeat(64);
        newer.relay.as_mut().unwrap().launch_serial = 2;
        current.selected.insert(
            0,
            Selected {
                assignment: newer,
                helper: None,
            },
        );
        let mut stopped: Receipt = serde_json::from_value(json!({
            "version":1,"run":current.run,"owner":current.owner,
            "namespace":"3".repeat(64),"plan_id":current.plan,
            "phase":"stopped-data-retained","readiness":{},"resources":{
                "container:web":{"kind":"container","key":"web","name":"old-web",
                    "id":assignment.container_id,"image":null,"phase":"absent"},
                "network:default":{"kind":"network","key":"default","name":"old-network",
                    "id":assignment.network_id,"image":null,"phase":"absent"}
            },
            "relay_cleanup":{"version":1,"runtime":[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
                "boot":[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
                "operation":[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
                "effect":vec![1;32],
                "control_root":"/private/old","phase":"confirmed"}
        }))
        .unwrap();
        let path = fixture.0.join("relay-cleanup-bridges.json");
        state::write(&path, &prior).unwrap();
        let mut active = stopped.clone();
        active.phase = "ready-observed".into();
        active.relay_cleanup = None;
        active.resources.get_mut("container:web").unwrap().id = Some("a".repeat(64));
        active.resources.get_mut("network:default").unwrap().id = Some("b".repeat(64));
        assert!(capture_prior_generation(&fixture.0, &current, &active).is_err());
        super::super::restore_history::retain(&fixture.0, &stopped).unwrap();
        assert!(
            capture_prior_generation(&fixture.0, &current, &active)
                .unwrap()
                .is_some()
        );
        stopped.resources.get_mut("container:web").unwrap().id = Some("c".repeat(64));
        super::super::restore_history::retain(&fixture.0, &stopped).unwrap();
        assert!(capture_prior_generation(&fixture.0, &current, &active).is_err());
        stopped.resources.get_mut("container:web").unwrap().id = Some(assignment.container_id);
        stopped.resources.get_mut("container:web").unwrap().phase = "started".into();
        super::super::restore_history::retain(&fixture.0, &stopped).unwrap();
        assert!(capture_prior_generation(&fixture.0, &current, &active).is_err());
    }
    /// HACK-2456, as seen on a real VM: the run was stopped in boot A (which left its
    /// bridge sidecar), restored in boot B after the pool restarted, and stranded when the
    /// pool stopped under it. Recovery in boot C finds A's sidecar, two boots back. It is
    /// accepted once the restore history proves that generation stopped, and refused when
    /// it names the live boot.
    /// HACK-2550, the shape of z338-N and z282-N: a completed recovery in boot B of the
    /// run of boot A left this selection; the pool is now in boot C. It is admitted by
    /// the run's own evidence, and refused for any other pool, boot, helper or binding.
    #[test]
    fn a_completed_recovery_selection_is_admitted_in_a_later_boot() {
        let (a, b, c) = (
            "11111111-1111-1111-1111-111111111111",
            "22222222-2222-2222-2222-222222222222",
            "33333333-3333-3333-3333-333333333333",
        );
        let mut completed = selection(2);
        completed.boot = b.into();
        completed.previous_boot = Some(a.into());
        completed.capacity = 1;
        let assignment = Assignment {
            loopback_port: None,
            reservation: "d".repeat(32),
            run: completed.run.clone(),
            service: "web".into(),
            generation: "e".repeat(64),
            container_id: "f".repeat(64),
            network_id: "1".repeat(64),
            boot_id: a.into(),
            phase: "running".into(),
            relay: Some(relay::Relay {
                transport: relay::Transport::ReservationV1,
                launch_serial: 1,
                binary_sha256: "2".repeat(64),
                target_pid: 10,
                target_start: 10,
                port: 8080,
            }),
        };
        completed.selected.insert(
            0,
            Selected {
                assignment: assignment.clone(),
                helper: None,
            },
        );
        let receipt: Receipt = serde_json::from_value(json!({
            "version":1,"run":completed.run,"owner":completed.owner,
            "namespace":"3".repeat(64),"plan_id":completed.plan,
            "phase":"stopped-data-retained","readiness":{},"resources":{
                "container:web":{"kind":"container","key":"web","name":"owned-web",
                    "id":assignment.container_id,"image":null,"phase":"absent"},
                "network:default":{"kind":"network","key":"default","name":"owned-network",
                    "id":assignment.network_id,"image":null,"phase":"absent"}
            }
        }))
        .unwrap();
        let admit = |selection: &Selection, incarnation: &str, current: &str| {
            admit_completed_selection(selection, &receipt, incarnation, current, 1)
        };
        admit(&completed, &completed.owner, c).unwrap();
        // Neither recorded boot may be the live one.
        assert!(admit(&completed, &completed.owner, b).is_err());
        assert!(admit(&completed, &completed.owner, a).is_err());
        // Another pool's selection, or one without the boot it selected from.
        assert!(admit(&completed, &"9".repeat(32), c).is_err());
        let mut without_previous = completed.clone();
        without_previous.previous_boot = None;
        assert!(admit(&without_previous, &completed.owner, c).is_err());
        // A live helper or predecessor evidence is not a completed recovery's selection.
        let mut with_helper = completed.clone();
        with_helper.selected.get_mut(&0).unwrap().helper = Some(
            serde_json::from_value(json!({
                "pid":10,"start":10,"executable_device":1,"executable_inode":1,
                "socket_device":1,"socket_inode":1,"kernel_socket_inode":1
            }))
            .unwrap(),
        );
        assert!(admit(&with_helper, &completed.owner, c).is_err());
        let mut with_predecessor = completed.clone();
        with_predecessor.predecessor_owner = Some("4".repeat(64));
        assert!(admit(&with_predecessor, &completed.owner, c).is_err());
        // Bindings must still match the receipt.
        let mut foreign_binding = completed.clone();
        foreign_binding
            .selected
            .get_mut(&0)
            .unwrap()
            .assignment
            .container_id = "5".repeat(64);
        assert!(admit(&foreign_binding, &completed.owner, c).is_err());
        assert!(admit_completed_selection(&completed, &receipt, &completed.owner, c, 2).is_err());
    }

    #[test]
    fn prior_generation_from_a_boot_before_the_runs_own_is_accepted() {
        let fixture = Fixture::new();
        let stopped_boot = "00000000-0000-0000-0000-000000000000";
        let old_boot = "11111111-1111-1111-1111-111111111111";
        let new_boot = "22222222-2222-2222-2222-222222222222";
        let mut current = selection(2);
        current.boot = new_boot.into();
        current.previous_boot = Some(old_boot.into());
        current.capacity = 1;
        let assignment = Assignment {
            loopback_port: None,
            reservation: "d".repeat(32),
            run: current.run.clone(),
            service: "web".into(),
            generation: "e".repeat(64),
            container_id: "f".repeat(64),
            network_id: "1".repeat(64),
            boot_id: stopped_boot.into(),
            phase: "running".into(),
            relay: Some(relay::Relay {
                transport: relay::Transport::ReservationV1,
                launch_serial: 1,
                binary_sha256: "2".repeat(64),
                target_pid: 10,
                target_start: 10,
                port: 8080,
            }),
        };
        let mut prior = selection(1);
        prior.boot = stopped_boot.into();
        prior.capacity = 1;
        prior.selected.insert(
            0,
            Selected {
                assignment: assignment.clone(),
                helper: Some(
                    serde_json::from_value(json!({
                        "pid":10,"start":10,"executable_device":1,"executable_inode":1,
                        "socket_device":1,"socket_inode":1,"kernel_socket_inode":1
                    }))
                    .unwrap(),
                ),
            },
        );
        let mut newer = assignment.clone();
        newer.container_id = "a".repeat(64);
        newer.network_id = "b".repeat(64);
        newer.boot_id = old_boot.into();
        newer.relay.as_mut().unwrap().launch_serial = 2;
        current.selected.insert(
            0,
            Selected {
                assignment: newer,
                helper: None,
            },
        );
        let stopped: Receipt = serde_json::from_value(json!({
            "version":1,"run":current.run,"owner":current.owner,
            "namespace":"3".repeat(64),"plan_id":current.plan,
            "phase":"stopped-data-retained","readiness":{},"resources":{
                "container:web":{"kind":"container","key":"web","name":"old-web",
                    "id":assignment.container_id,"image":null,"phase":"absent"},
                "network:default":{"kind":"network","key":"default","name":"old-network",
                    "id":assignment.network_id,"image":null,"phase":"absent"}
            },
            "relay_cleanup":{"version":1,"runtime":[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
                "boot":[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
                "operation":[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
                "effect":vec![1;32],
                "control_root":"/private/old","phase":"confirmed"}
        }))
        .unwrap();
        state::write(&fixture.0.join("relay-cleanup-bridges.json"), &prior).unwrap();
        let mut active = stopped.clone();
        active.phase = "ready-observed".into();
        active.relay_cleanup = None;
        active.resources.get_mut("container:web").unwrap().id = Some("a".repeat(64));
        active.resources.get_mut("network:default").unwrap().id = Some("b".repeat(64));
        // Without the restore history nothing proves the older generation stopped.
        assert!(capture_prior_generation(&fixture.0, &current, &active).is_err());
        super::super::restore_history::retain(&fixture.0, &stopped).unwrap();
        assert!(
            capture_prior_generation(&fixture.0, &current, &active)
                .unwrap()
                .is_some()
        );
        // A sidecar naming the live boot is never a completed earlier generation.
        let mut live = prior.clone();
        live.boot = new_boot.into();
        state::write(&fixture.0.join("relay-cleanup-bridges.json"), &live).unwrap();
        assert!(capture_prior_generation(&fixture.0, &current, &active).is_err());
    }
    #[test]
    fn a_started_run_that_never_published_proves_its_prior_from_the_stopped_history() {
        // A run stopped (routed), restored, stranded in `started-observed` before
        // any publication, then recovered on a later boot: no current slots.
        let fixture = Fixture::new();
        let stopped_boot = "00000000-0000-0000-0000-000000000000";
        let old_boot = "11111111-1111-1111-1111-111111111111";
        let new_boot = "22222222-2222-2222-2222-222222222222";
        let mut current = selection(2);
        current.boot = new_boot.into();
        current.previous_boot = Some(old_boot.into());
        current.capacity = 1;
        assert!(current.selected.is_empty());
        let assignment = Assignment {
            loopback_port: None,
            reservation: "d".repeat(32),
            run: current.run.clone(),
            service: "web".into(),
            generation: "e".repeat(64),
            container_id: "f".repeat(64),
            network_id: "1".repeat(64),
            boot_id: stopped_boot.into(),
            phase: "running".into(),
            relay: Some(relay::Relay {
                transport: relay::Transport::ReservationV1,
                launch_serial: 1,
                binary_sha256: "2".repeat(64),
                target_pid: 10,
                target_start: 10,
                port: 8080,
            }),
        };
        let mut prior = selection(1);
        prior.boot = stopped_boot.into();
        prior.capacity = 1;
        prior.selected.insert(
            0,
            Selected {
                assignment: assignment.clone(),
                helper: Some(
                    serde_json::from_value(json!({
                        "pid":10,"start":10,"executable_device":1,"executable_inode":1,
                        "socket_device":1,"socket_inode":1,"kernel_socket_inode":1
                    }))
                    .unwrap(),
                ),
            },
        );
        let stopped: Receipt = serde_json::from_value(json!({
            "version":1,"run":current.run,"owner":current.owner,
            "namespace":"3".repeat(64),"plan_id":current.plan,
            "phase":"stopped-data-retained","readiness":{},"resources":{
                "container:web":{"kind":"container","key":"web","name":"old-web",
                    "id":assignment.container_id,"image":null,"phase":"absent"},
                "network:default":{"kind":"network","key":"default","name":"old-network",
                    "id":assignment.network_id,"image":null,"phase":"absent"}
            },
            "relay_cleanup":{"version":1,"runtime":[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
                "boot":[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
                "operation":[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
                "effect":vec![1;32],
                "control_root":"/private/old","phase":"confirmed"}
        }))
        .unwrap();
        let sidecar = fixture.0.join("relay-cleanup-bridges.json");
        state::write(&sidecar, &prior).unwrap();
        let mut started = stopped.clone();
        started.phase = "restoring".into();
        started.relay_cleanup = None;
        started.resources.get_mut("container:web").unwrap().id = Some("a".repeat(64));
        started.resources.get_mut("network:default").unwrap().id = Some("b".repeat(64));
        super::super::super::mark_started(&mut started).unwrap();
        // Nothing proves the prior generation stopped without its restore history.
        assert!(capture_prior_generation(&fixture.0, &current, &started).is_err());
        super::super::super::restore_history::retain(&fixture.0, &stopped).unwrap();
        assert!(
            capture_prior_generation(&fixture.0, &current, &started)
                .unwrap()
                .is_some()
        );
        // The proof `execute` then requires of a captured prior generation.
        assert!(
            super::super::super::restore_history::confirms_prior_generation(&fixture.0, &started)
                .unwrap()
        );
        // A run that may have published still needs current routes to order against.
        let mut ready = started.clone();
        ready.set_phase("ready-observed");
        assert!(capture_prior_generation(&fixture.0, &current, &ready).is_err());
        // A sidecar from the live boot is never a completed earlier generation.
        let mut live = prior.clone();
        live.boot = new_boot.into();
        state::write(&sidecar, &live).unwrap();
        assert!(capture_prior_generation(&fixture.0, &current, &started).is_err());
        // A fresh started run has no sidecar: there is nothing to capture.
        fs::remove_file(&sidecar).unwrap();
        assert!(
            capture_prior_generation(&fixture.0, &current, &started)
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn interrupted_release_reuses_only_the_exact_prior_bridge_selection() {
        let fixture = Fixture::new();
        let old_boot = "11111111-1111-1111-1111-111111111111";
        let mut prior = selection(2);
        prior.boot = old_boot.into();
        prior.capacity = 1;
        let assignment = Assignment {
            loopback_port: None,
            reservation: "d".repeat(32),
            run: prior.run.clone(),
            service: "web".into(),
            generation: "e".repeat(64),
            container_id: "f".repeat(64),
            network_id: "1".repeat(64),
            boot_id: old_boot.into(),
            phase: "running".into(),
            relay: Some(relay::Relay {
                transport: relay::Transport::ReservationV1,
                launch_serial: 1,
                binary_sha256: "2".repeat(64),
                target_pid: 10,
                target_start: 10,
                port: 8080,
            }),
        };
        prior.selected.insert(
            0,
            Selected {
                assignment: assignment.clone(),
                helper: Some(
                    serde_json::from_value(json!({
                        "pid":10,"start":10,"executable_device":1,"executable_inode":1,
                        "socket_device":1,"socket_inode":1,"kernel_socket_inode":1
                    }))
                    .unwrap(),
                ),
            },
        );
        let mut current = selection(2);
        current.boot = "22222222-2222-2222-2222-222222222222".into();
        current.previous_boot = Some(old_boot.into());
        current.capacity = 1;
        current.selected.insert(
            0,
            Selected {
                assignment: assignment.clone(),
                helper: None,
            },
        );
        let mut receipt: Receipt = serde_json::from_value(json!({
            "version":1,"run":current.run,"owner":current.owner,
            "namespace":"3".repeat(64),"plan_id":current.plan,
            "phase":"cleanup-intent","readiness":{},"resources":{
                "container:web":{"kind":"container","key":"web","name":"owned-web",
                    "id":assignment.container_id,"image":null,"phase":"started"},
                "network:default":{"kind":"network","key":"default","name":"owned-network",
                    "id":assignment.network_id,"image":null,"phase":"created"}
            },
            "relay_cleanup":{"version":1,"runtime":[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
                "boot":[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
                "operation":[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
                "effect":vec![1;32],
                "control_root":"/private/owned","phase":"pending"}
        }))
        .unwrap();
        let context = super::super::host_relay::context(&receipt.owner, old_boot).unwrap();
        let marker = receipt.relay_cleanup.as_mut().unwrap();
        marker.runtime = context.runtime;
        marker.boot = context.boot;
        assert!(prior_generation(
            &fixture.0, &prior, &current, None, &receipt
        ));
        receipt.phase = "ready-observed".into();
        assert!(!prior_generation(
            &fixture.0, &prior, &current, None, &receipt
        ));
        receipt.phase = "cleanup-intent".into();
        current
            .selected
            .get_mut(&0)
            .unwrap()
            .assignment
            .container_id = "9".repeat(64);
        assert!(!prior_generation(
            &fixture.0, &prior, &current, None, &receipt
        ));
    }
    #[test]
    fn empty_interrupted_selection_requires_exact_receipt_and_pinned_predecessor() {
        let fixture = Fixture::new();
        let old_boot = "11111111-1111-1111-1111-111111111111";
        let mut prior = selection(7);
        prior.boot = old_boot.into();
        let mut current = selection(7);
        current.boot = "22222222-2222-2222-2222-222222222222".into();
        current.previous_boot = Some(old_boot.into());
        // A real capture fills this from predecessor_owner after verifying the
        // exact dead pinned endpoint; this comparison only checks its shape.
        current.predecessor_owner = Some("f".repeat(64));
        let context = super::super::host_relay::context(&current.owner, old_boot).unwrap();
        let receipt: Receipt = serde_json::from_value(json!({
            "version":1,"run":current.run,"owner":current.owner,
            "namespace":"d".repeat(64),"plan_id":current.plan,
            "phase":"cleanup-intent","readiness":{},"resources":{},
            "relay_startup":{"control_only":true,"guest_root":null,
                "control_root":"/private/owned","artifact":"e".repeat(64),"services":{}},
            "relay_cleanup":{"version":1,"runtime":context.runtime,"boot":context.boot,
                "operation":[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
                "effect":vec![1;32],"control_root":"/private/owned","phase":"pending"}
        }))
        .unwrap();
        state::write(&fixture.0.join("relay-cleanup-bridges.json"), &prior).unwrap();
        assert!(interrupted_release(&prior, &current, &receipt));
        assert!(
            capture_prior_generation(&fixture.0, &current, &receipt)
                .unwrap()
                .is_some()
        );
        let mut changed = current.clone();
        changed.predecessor_owner = None;
        assert!(!interrupted_release(&prior, &changed, &receipt));
        changed = current.clone();
        changed.owner = "9".repeat(32);
        assert!(!interrupted_release(&prior, &changed, &receipt));
        changed = current.clone();
        changed.run = "9".repeat(32);
        assert!(!interrupted_release(&prior, &changed, &receipt));
        changed = current.clone();
        changed.plan = "9".repeat(64);
        assert!(!interrupted_release(&prior, &changed, &receipt));
        changed = current.clone();
        changed.previous_boot = Some("foreign".into());
        assert!(!interrupted_release(&prior, &changed, &receipt));
        let mut changed_receipt = receipt.clone();
        changed_receipt.phase = "ready-observed".into();
        assert!(!interrupted_release(&prior, &current, &changed_receipt));
        changed_receipt = receipt.clone();
        changed_receipt.relay_cleanup.as_mut().unwrap().boot = [2; 16];
        assert!(!interrupted_release(&prior, &current, &changed_receipt));
        changed_receipt = receipt.clone();
        changed_receipt.relay_startup.as_mut().unwrap().control_only = false;
        assert!(!interrupted_release(&prior, &current, &changed_receipt));
        prior.serial = 8;
        assert!(!interrupted_release(&prior, &current, &receipt));
        state::write(&fixture.0.join("relay-cleanup-bridges.json"), &prior).unwrap();
        assert!(capture_prior_generation(&fixture.0, &current, &receipt).is_err());
    }
    fn pending(root: &std::path::Path, bytes: &[u8]) -> PathBuf {
        let path = root.join("relay-cleanup-bridges.pending");
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    }
    #[test]
    fn recovery_creates_missing_selection_and_preserves_untrusted_pending_bytes() {
        let fixture = Fixture::new();
        recover_persist(&fixture.0, &selection(0)).unwrap();
        let committed = fixture.0.join("relay-cleanup-bridges.json");
        let loaded: Selection = state::read(&committed).unwrap();
        assert!(loaded == selection(0));
        let original = b"{truncated,not-authority";
        let partial = pending(&fixture.0, original);
        recover_persist(&fixture.0, &selection(1)).unwrap();
        assert!(!partial.exists());
        assert_eq!(
            fs::read(
                fixture
                    .0
                    .join("relay-cleanup-bridges-recovery-1/interrupted.pending")
            )
            .unwrap(),
            original
        );
        let loaded: Selection = state::read(&committed).unwrap();
        assert!(
            loaded == selection(1),
            "fresh matched selection is persisted instead of pending bytes"
        );
        assert!(
            fixture
                .0
                .join("relay-cleanup-bridges-recovery-1/retention.json")
                .is_file()
        );
    }
    #[test]
    fn recovery_retention_quota_preserves_pending_and_committed_evidence() {
        let fixture = Fixture::new();
        for index in 1..=8 {
            pending(&fixture.0, format!("interrupted-{index}").as_bytes());
            recover_persist(&fixture.0, &selection(index)).unwrap();
        }
        let committed = fixture.0.join("relay-cleanup-bridges.json");
        let previous = fs::read(&committed).unwrap();
        let partial = pending(&fixture.0, b"ninth-interruption");
        assert_eq!(
            recover_persist(&fixture.0, &selection(9)).unwrap_err().code,
            "graph_recovery_retention"
        );
        assert_eq!(fs::read(partial).unwrap(), b"ninth-interruption");
        assert_eq!(fs::read(committed).unwrap(), previous);
        for index in 1..=8 {
            assert_eq!(
                fs::read(fixture.0.join(format!(
                    "relay-cleanup-bridges-recovery-{index}/interrupted.pending"
                )))
                .unwrap(),
                format!("interrupted-{index}").as_bytes()
            );
        }
    }
    #[test]
    fn recovery_refuses_aliased_or_oversized_pending_without_replacing_selection() {
        let fixture = Fixture::new();
        recover_persist(&fixture.0, &selection(0)).unwrap();
        let committed = fixture.0.join("relay-cleanup-bridges.json");
        let previous = fs::read(&committed).unwrap();
        let partial = fixture.0.join("relay-cleanup-bridges.pending");
        symlink(&committed, &partial).unwrap();
        assert!(recover_persist(&fixture.0, &selection(1)).is_err());
        assert!(partial.is_symlink());
        fs::remove_file(&partial).unwrap();
        pending(&fixture.0, &vec![b'x'; 65537]);
        assert!(recover_persist(&fixture.0, &selection(1)).is_err());
        assert_eq!(fs::metadata(partial).unwrap().len(), 65537);
        assert_eq!(fs::read(committed).unwrap(), previous);
        assert!(!fixture.0.join("relay-cleanup-bridges-recovery-1").exists());
    }

    fn exit_proof(previous: &str) -> ExitedPredecessor {
        ExitedPredecessor {
            previous_boot: previous.into(),
            control_root: "/private/owned".into(),
            process: crate::provider::identity::ProcessIdentity {
                linux_boot_id: None,
                linux_pid_ns_ino: None,
                linux_pidfs_ino: None,
                pid: 2_000_000,
                start_micros: 1,
                uid: 501,
                executable: "/bin/sleep".into(),
            },
            witness_sha256: "a".repeat(64),
        }
    }

    #[test]
    fn a_routeless_ready_run_supersedes_its_own_empty_sidecar_only_with_a_predecessor_proof() {
        // HACK-2711 (real VM): a ready run with no published port, restored after a
        // stop in the boot it then died in, recovered on a later boot. Its prior
        // sidecar is that stop's empty selection; no current slot names the run.
        let fixture = Fixture::new();
        let old_boot = "11111111-1111-1111-1111-111111111111";
        let mut prior = selection(3);
        prior.boot = old_boot.into();
        let mut current = selection(3);
        current.boot = "22222222-2222-2222-2222-222222222222".into();
        current.previous_boot = Some(old_boot.into());
        let ready: Receipt = serde_json::from_value(json!({
            "version":1,"run":current.run,"owner":current.owner,
            "namespace":"3".repeat(64),"plan_id":current.plan,
            "phase":"ready-observed","readiness":{},"resources":{},
            "relay_startup":{"control_only":true,"guest_root":null,
                "control_root":"/private/owned","artifact":"e".repeat(64),"services":{}}
        }))
        .unwrap();
        state::write(&fixture.0.join("relay-cleanup-bridges.json"), &prior).unwrap();
        // Before this change (the negative control): an empty current selection of a
        // ready run never supersedes a prior one, whatever proves its relay owner.
        assert!(capture_prior_generation(&fixture.0, &current, &ready).is_err());
        current.predecessor_exit = Some(exit_proof(old_boot));
        assert!(
            capture_prior_generation(&fixture.0, &current, &ready)
                .unwrap()
                .is_some()
        );
        // The pinned dead endpoint is the same proof where it is still published.
        let mut pinned = current.clone();
        pinned.predecessor_exit = None;
        pinned.predecessor_owner = Some("b".repeat(64));
        assert!(
            capture_prior_generation(&fixture.0, &pinned, &ready)
                .unwrap()
                .is_some()
        );
        // The empty prior must name the boot the run died in.
        let mut older = prior.clone();
        older.boot = "00000000-0000-0000-0000-000000000000".into();
        state::write(&fixture.0.join("relay-cleanup-bridges.json"), &older).unwrap();
        assert!(capture_prior_generation(&fixture.0, &current, &ready).is_err());
        // Nor may it come from a later registry state than the successor's.
        let mut later = prior.clone();
        later.serial = 4;
        state::write(&fixture.0.join("relay-cleanup-bridges.json"), &later).unwrap();
        assert!(capture_prior_generation(&fixture.0, &current, &ready).is_err());
        // A prior that held routes is never superseded by an empty successor.
        let (mut routed, _) = live_selection();
        routed.boot = old_boot.into();
        routed.run = current.run.clone();
        routed.plan = current.plan.clone();
        routed.capacity = current.capacity;
        assert!(!routeless_successor(&routed, &current));
        // An exit proof never accompanies routes or another predecessor proof.
        let mut both = current.clone();
        both.predecessor_owner = Some("b".repeat(64));
        assert!(validate_bindings(&ready, &both, Some(old_boot)).is_err());
    }

    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn sleeper() -> (Child, crate::provider::identity::ProcessIdentity) {
        let child = Child(
            std::process::Command::new("/bin/sleep")
                .arg("60")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let process = crate::provider::identity::observe(child.0.id() as i32).unwrap();
        (child, process)
    }
    /// A disposable run-scoped control root for `process`, as its relay owner
    /// leaves it after a clean exit: only the publication's operation lock.
    fn exited_root(
        state_root: &std::path::Path,
        receipt: &mut Receipt,
        boot: &str,
        process: &crate::provider::identity::ProcessIdentity,
    ) -> crate::owned_tmp_root::OwnedTmpRoot {
        // Owned before anything creates it, so a panic still removes it.
        let root = crate::owned_tmp_root::OwnedTmpRoot::new(
            super::super::super::startup::process_control_root(
                state_root,
                &receipt.owner,
                boot,
                &receipt.run,
                process,
            )
            .unwrap(),
        );
        // Exclusive creation under a digest of this fixture's unique state root
        // scopes the directory; it never names a runtime home.
        fs::DirBuilder::new().mode(0o700).create(&*root).unwrap();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(root.join("relay-control"))
            .unwrap();
        drop(state::Lock::acquire(&root.join("relay-control")).unwrap());
        receipt.relay_startup.as_mut().unwrap().control_root = root.to_path_buf();
        root
    }

    #[test]
    fn a_cleanly_exited_relay_owner_is_proved_only_for_its_dead_process_and_boot() {
        let state = Fixture::new();
        let previous = "11111111-1111-1111-1111-111111111111";
        let mut receipt: Receipt = serde_json::from_value(json!({
            "version":1,"run":"a".repeat(32),"owner":"b".repeat(32),
            "namespace":"c".repeat(64),"plan_id":"d".repeat(64),
            "phase":"ready-observed","readiness":{},"resources":{},
            "relay_startup":{"control_only":true,"guest_root":null,
                "control_root":"/private/owned","artifact":"e".repeat(64),"services":{}}
        }))
        .unwrap();
        let (mut dead, process) = sleeper();
        let root = exited_root(&state.0, &mut receipt, previous, &process);
        // Its relay owner's process is still alive: no exit is proved.
        assert!(exited_predecessor(&state.0, &receipt, previous, &process).is_err());
        dead.0.kill().unwrap();
        dead.0.wait().unwrap();
        let proof = exited_predecessor(&state.0, &receipt, previous, &process).unwrap();
        assert_eq!(proof.previous_boot, previous);
        assert_eq!(proof.control_root, root.to_path_buf());
        assert!(hex(&proof.witness_sha256, 64));
        // Repeated observation of the unchanged evidence is the same proof.
        assert!(exited_predecessor(&state.0, &receipt, previous, &process).unwrap() == proof);
        // Another boot, another process or another state root derive another root.
        assert!(exited_predecessor(&state.0, &receipt, "other-boot", &process).is_err());
        let (_live, other) = sleeper();
        assert!(exited_predecessor(&state.0, &receipt, previous, &other).is_err());
        assert!(
            exited_predecessor(
                std::path::Path::new("/private/other"),
                &receipt,
                previous,
                &process
            )
            .is_err()
        );
        // A publication still present (partial or whole) is not a clean exit.
        let record = root.join("relay-control/owner.json");
        fs::write(&record, b"{}").unwrap();
        fs::set_permissions(&record, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(exited_predecessor(&state.0, &receipt, previous, &process).is_err());
        fs::remove_file(&record).unwrap();
        // A recreated publication directory has another lock identity.
        let lock = root.join("relay-control/operation.lock");
        fs::remove_file(&lock).unwrap();
        drop(state::Lock::acquire(&root.join("relay-control")).unwrap());
        assert!(exited_predecessor(&state.0, &receipt, previous, &process).unwrap() != proof);
        // An unsettled relay startup is never eligible.
        let mut pending = receipt.clone();
        pending.relay_startup.as_mut().unwrap().control_only = false;
        assert!(exited_predecessor(&state.0, &pending, previous, &process).is_err());
    }

    #[test]
    fn a_routeless_selection_falls_back_to_the_exit_only_with_the_dead_owner() {
        let fixture = Fixture::new();
        let candidate = Candidate::discover(&fixture.0).unwrap();
        let previous = "11111111-1111-1111-1111-111111111111";
        let mut receipt: Receipt = serde_json::from_value(json!({
            "version":1,"run":"a".repeat(32),"owner":"b".repeat(32),
            "namespace":"c".repeat(64),"plan_id":"d".repeat(64),
            "phase":"failed-retained","readiness":{},"resources":{},
            "relay_startup":{"control_only":true,"guest_root":null,
                "control_root":"/private/owned","artifact":"e".repeat(64),"services":{}}
        }))
        .unwrap();
        let (mut dead, process) = sleeper();
        let _root = exited_root(&candidate.state_root, &mut receipt, previous, &process);
        dead.0.kill().unwrap();
        dead.0.wait().unwrap();
        let mut selection = selection(1);
        // Without the dead owner the pinned refusal stands, as before (HACK-2711).
        let refused =
            select_predecessor(&candidate, &mut selection, &receipt, previous, None, None)
                .unwrap_err();
        assert_eq!(refused.code, "relay_owner_refused");
        assert!(selection.predecessor_exit.is_none());
        select_predecessor(
            &candidate,
            &mut selection,
            &receipt,
            previous,
            None,
            Some(&process),
        )
        .unwrap();
        assert!(selection.predecessor_owner.is_none());
        assert!(
            selection.predecessor_exit
                == Some(
                    exited_predecessor(&candidate.state_root, &receipt, previous, &process)
                        .unwrap()
                )
        );
        // Another process named as the dead owner keeps the pinned refusal.
        let (_live, other) = sleeper();
        let mut other_selection = super::tests::selection(1);
        assert_eq!(
            select_predecessor(
                &candidate,
                &mut other_selection,
                &receipt,
                previous,
                None,
                Some(&other),
            )
            .unwrap_err()
            .code,
            "relay_owner_refused"
        );
    }
}
