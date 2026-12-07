//! Short-lived graph selection for outbound host relays, under the VM mutation lease.
use super::*;
use crate::provider::{
    host_endpoint::HostEndpoint,
    relay_owner::{Context, Grant, GraphScope, RelayOwner, publication::dead},
};
use sha2::{Digest, Sha256};

fn refused() -> CandidateError {
    error(
        "graph_relay_identity",
        "Relay service is not a current, ready owned graph generation.",
    )
}
pub(super) fn context(owner: &str, boot: &str) -> Result<Context, CandidateError> {
    if !hex(owner, 32)
        || boot.is_empty()
        || boot.len() > 128
        || boot.bytes().any(|b| b.is_ascii_control())
    {
        return Err(refused());
    }
    let digest = |domain: &[u8], value: &str| {
        let mut hash = Sha256::new();
        hash.update(domain);
        hash.update(value.as_bytes());
        let full = hash.finalize();
        let mut id = [0; 16];
        id.copy_from_slice(&full[..16]);
        id
    };
    let context = Context {
        runtime: digest(b"Hack graph relay runtime v1\0", owner),
        boot: digest(b"Hack graph relay boot v1\0", boot),
    };
    if context.runtime == [0; 16] || context.boot == [0; 16] {
        return Err(refused());
    }
    Ok(context)
}
/// Explicit enrolled-owner cleanup. Enrollment is durable before admission and blocks
/// ordinary mutation until the enrolled workflow retires and confirms the graph.
/// Environment and probe inventories are bound before effects and independently
/// checked after cleanup; missing or changed allocations refuse confirmation.
pub fn cleanup_with_relay(
    candidate: &Candidate,
    run: &str,
    remove_data: bool,
    endpoint: &crate::provider::relay_owner::publication::PinnedEndpoint,
) -> Result<Receipt, CandidateError> {
    cleanup_with_relay_expected(candidate, run, remove_data, endpoint, None)
}
pub(super) fn cleanup_with_relay_expected(
    candidate: &Candidate,
    run: &str,
    remove_data: bool,
    endpoint: &crate::provider::relay_owner::publication::PinnedEndpoint,
    expected_generation: Option<(&str, std::time::Instant)>,
) -> Result<Receipt, CandidateError> {
    cleanup_with_relay_captured(
        candidate,
        run,
        remove_data,
        endpoint,
        expected_generation,
        None,
    )
}

pub(super) fn cleanup_with_relay_captured(
    candidate: &Candidate,
    run: &str,
    remove_data: bool,
    endpoint: &crate::provider::relay_owner::publication::PinnedEndpoint,
    expected_generation: Option<(&str, std::time::Instant)>,
    failure: Option<startup_failure::Failure>,
) -> Result<Receipt, CandidateError> {
    let engine = Engine::connect_cleanup_wait(candidate)?;
    cleanup_with_relay_captured_with_engine(
        candidate,
        &engine,
        run,
        remove_data,
        endpoint,
        expected_generation,
        failure,
    )
}

pub(super) fn cleanup_with_relay_captured_with_engine(
    candidate: &Candidate,
    engine: &Engine<'_>,
    run: &str,
    remove_data: bool,
    endpoint: &crate::provider::relay_owner::publication::PinnedEndpoint,
    expected_generation: Option<(&str, std::time::Instant)>,
    failure: Option<startup_failure::Failure>,
) -> Result<Receipt, CandidateError> {
    use crate::provider::relay_owner::lifecycle_intent::Coordinator;
    let (mut receipt, root) = load(candidate, engine, run)?;
    // Compare under the same mutation lease that performs cleanup. A stale client
    // cannot stop the newer execution between observation and retirement.
    if let Some((expected, deadline)) = expected_generation {
        super::foreground::redelivery::check_generation(&receipt, expected)?;
        super::check_environment_deadline(deadline)?;
    }
    // Fold pre-stop evidence into cleanup's required journal commit. A separate
    // diagnostic write must not leave state.pending and prevent the owned stop.
    if failure.is_some_and(|failure| !startup_failure::capture_for_cleanup(&mut receipt, failure)) {
        startup_failure::unrecorded();
    }
    cleanup_preflight(engine, &receipt, &root, remove_data)?;
    if receipt
        .relay_startup
        .as_ref()
        .is_some_and(|startup| startup.control_root != endpoint.runtime_root())
    {
        return Err(refused());
    }
    if let Some(marker) = &receipt.relay_cleanup {
        if marker.control_root != endpoint.runtime_root() {
            return Err(error(
                "graph_relay_enrollment",
                "Cleanup must use the graph's enrolled relay owner; no mutation was performed.",
            ));
        }
        match marker.phase {
            cleanup_enrollment::Phase::Pending => return Err(refused()),
            cleanup_enrollment::Phase::Confirmed => require_acknowledged_enrollment(&receipt)?,
            cleanup_enrollment::Phase::Dormant => {}
        }
    }
    let scope = graph_scope(context(&receipt.owner, engine.guest().boot_id())?, run)?;
    let environment = environment::cleanup_inventory(candidate, engine, &receipt, &root)?;
    bridges::cleanup::retire_exited_for_cleanup(candidate, engine, &receipt)?;
    let bridge_selection = bridges::cleanup::capture(candidate, engine, &receipt)?;
    let effect = cleanup_effect(
        &receipt,
        engine.guest().boot_id(),
        remove_data,
        &(&environment, &bridge_selection),
    )?;
    if let Some((_, deadline)) = expected_generation {
        super::check_environment_deadline(deadline)?;
    }
    let mut coordinator =
        Coordinator::begin_graph_enrolled(endpoint, scope, effect, None, |selection| {
            receipt.relay_cleanup = Some(cleanup_enrollment::RelayCleanup::new(
                endpoint.runtime_root(),
                &selection,
            )?);
            state::write(&root.join("state.json"), &receipt)?;
            #[cfg(test)]
            fault_pause(&root, run, "relay-before-admission")?;
            Ok(())
        })?;
    #[cfg(test)]
    fault_pause(&root, run, "relay-before-selection")?;
    bridges::cleanup::persist(&root, &bridge_selection)?;
    coordinator.prepare_graph(endpoint, Duration::from_secs(5))?;
    let mut cleaned = coordinator.execute(effect, || {
        if let Some((_, deadline)) = expected_generation {
            super::check_environment_deadline(deadline)?;
        }
        cleanup_owned(candidate, engine, receipt, &root, remove_data)
    })?;
    #[cfg(test)]
    fault_pause(&root, run, "relay-after-effect")?;
    coordinator.confirm(effect, || {
        inspect_cleanup(
            candidate,
            engine,
            &cleaned,
            remove_data,
            &environment,
            &bridge_selection,
        )
    })?;
    finish_confirmation(&mut coordinator, &mut cleaned, &root, None, None)?;
    Ok(cleaned)
}

/// Resume only a pre-effect intent after fresh evidence matches its original effect.
/// Interrupted selection bytes are retained, never promoted as authority. Retirement
/// requires a fresh owner exchange; EffectStarted is never executed a second time.
pub fn resume_relay_cleanup(
    candidate: &Candidate,
    run: &str,
    remove_data: bool,
    control_root: &std::path::Path,
    selection: crate::provider::relay_owner::lifecycle_intent::Selection,
    endpoint: &crate::provider::relay_owner::publication::PinnedEndpoint,
) -> Result<Receipt, CandidateError> {
    use crate::provider::relay_owner::lifecycle_intent::{Coordinator, Phase};
    let engine = Engine::connect_cleanup(candidate)?;
    let (receipt, root) = load(candidate, &engine, run)?;
    cleanup_preflight(&engine, &receipt, &root, remove_data)?;
    let marker = receipt.relay_cleanup.as_ref().ok_or_else(refused)?;
    if marker.phase != cleanup_enrollment::Phase::Pending
        || !marker.matches(control_root, &selection)
        || control_root != endpoint.runtime_root()
    {
        return Err(refused());
    }
    let expected = context(&receipt.owner, engine.guest().boot_id())?;
    let environment = environment::cleanup_inventory(candidate, &engine, &receipt, &root)?;
    let bridge_selection = bridges::cleanup::capture(candidate, &engine, &receipt)?;
    let effect = cleanup_effect(
        &receipt,
        engine.guest().boot_id(),
        remove_data,
        &(&environment, &bridge_selection),
    )?;
    if selection.context.runtime != expected.runtime
        || selection.context.boot != expected.boot
        || selection.effect != effect
    {
        return Err(refused());
    }
    let mut coordinator = match Coordinator::resume(control_root, marker.selection()) {
        Ok(coordinator) => coordinator,
        Err(_) => Coordinator::begin_graph_enrolled(
            endpoint,
            graph_scope(expected, run)?,
            effect,
            Some(marker.operation),
            |_| Ok(()),
        )?,
    };
    if coordinator.phase() != Phase::Intent {
        return Err(refused());
    }
    #[cfg(test)]
    fault_pause(&root, run, "relay-before-selection")?;
    bridges::cleanup::recover_persist(&root, &bridge_selection)?;
    coordinator.prepare_graph(endpoint, Duration::from_secs(5))?;
    let mut cleaned = coordinator.execute(effect, || {
        cleanup_owned(candidate, &engine, receipt, &root, remove_data)
    })?;
    #[cfg(test)]
    fault_pause(&root, run, "relay-after-effect")?;
    coordinator.confirm(effect, || {
        inspect_cleanup(
            candidate,
            &engine,
            &cleaned,
            remove_data,
            &environment,
            &bridge_selection,
        )
    })?;
    finish_confirmation(&mut coordinator, &mut cleaned, &root, None, None)?;
    Ok(cleaned)
}

/// Confirm an interrupted enrolled cleanup only if its full supported effect is
/// independently visible. This never repeats deletion, retirement or other effects.
/// The selection must come from explicit lifecycle-intent inspection.
pub fn confirm_relay_cleanup(
    candidate: &Candidate,
    run: &str,
    remove_data: bool,
    control_root: &std::path::Path,
    selection: crate::provider::relay_owner::lifecycle_intent::Selection,
) -> Result<Receipt, CandidateError> {
    confirm_relay_cleanup_fenced(
        candidate,
        run,
        remove_data,
        control_root,
        selection,
        None,
        None,
    )
}

pub(super) fn confirm_relay_cleanup_selected(
    candidate: &Candidate,
    run: &str,
    remove_data: bool,
    control_root: &std::path::Path,
    selection: crate::provider::relay_owner::lifecycle_intent::Selection,
    expected_identity: &str,
    relay_selection_sha256: &str,
) -> Result<Receipt, CandidateError> {
    confirm_relay_cleanup_fenced(
        candidate,
        run,
        remove_data,
        control_root,
        selection,
        Some(expected_identity),
        Some(relay_selection_sha256),
    )
}

fn confirm_relay_cleanup_fenced(
    candidate: &Candidate,
    run: &str,
    remove_data: bool,
    control_root: &std::path::Path,
    selection: crate::provider::relay_owner::lifecycle_intent::Selection,
    expected_identity: Option<&str>,
    relay_selection_sha256: Option<&str>,
) -> Result<Receipt, CandidateError> {
    use crate::provider::relay_owner::lifecycle_intent::{Coordinator, Phase};
    let engine = Engine::connect_cleanup(candidate)?;
    let (mut receipt, root) = archive::load_confirmation(candidate, &engine, run)?;
    let marker = receipt.relay_cleanup.as_ref().ok_or_else(refused)?;
    if !marker.matches(control_root, &selection)
        || marker.phase == cleanup_enrollment::Phase::Dormant
    {
        return Err(refused());
    }
    let expected = context(&receipt.owner, engine.guest().boot_id())?;
    let environment = environment::cleanup_inventory(candidate, &engine, &receipt, &root)?;
    let bridge_selection = bridges::cleanup::read(&engine, &receipt, &root)?;
    let effect = cleanup_effect(
        &receipt,
        engine.guest().boot_id(),
        remove_data,
        &(&environment, &bridge_selection),
    )?;
    if selection.context.runtime != expected.runtime
        || selection.context.boot != expected.boot
        || selection.effect != effect
    {
        return Err(refused());
    }
    let relay = match (expected_identity, relay_selection_sha256) {
        (Some(identity), Some(sha256)) => {
            use crate::provider::relay_owner::{lifecycle_intent::Inspection, publication::dead};
            let inspected = Inspection::load(control_root, expected)?;
            let witness =
                dead::CleanupWitness::acquire(control_root, expected, &inspected.process)?;
            if inspected.recovery_fingerprint != identity
                || inspected.owner == [0; 16]
                || inspected.publication == [0; 32]
                || witness.selection_sha256()? != sha256
                || witness
                    .present_identity()
                    .is_some_and(|(owner, publication)| {
                        inspected.owner != owner || inspected.publication != publication
                    })
            {
                return Err(refused());
            }
            Some(witness)
        }
        (None, None) => None,
        _ => return Err(refused()),
    };
    let mut coordinator = Coordinator::resume(control_root, selection)?;
    if let Some(identity) = expected_identity {
        coordinator.verify_recovery_identity(
            &marker.selection(),
            graph_scope(expected, run)?,
            identity,
        )?;
    }
    let inspect = || {
        let observed = inspect_cleanup(
            candidate,
            &engine,
            &receipt,
            remove_data,
            &environment,
            &bridge_selection,
        )?;
        if expected_identity.is_some() {
            interrupted_start_cleanup::verify_retained_volumes(&engine, &receipt)?;
        }
        verify_selected_relay(relay.as_ref())?;
        Ok(observed)
    };
    verify_selected_relay(relay.as_ref())?;
    match coordinator.phase() {
        Phase::EffectStarted => coordinator.confirm(effect, inspect)?,
        Phase::Confirmed if coordinator.acknowledgement_pending() => {
            inspect()?;
        }
        _ => return Err(refused()),
    }
    if let Some(identity) = expected_identity {
        coordinator.verify_recovery_identity(
            &marker.selection(),
            graph_scope(expected, run)?,
            identity,
        )?;
    }
    verify_selected_relay(relay.as_ref())?;
    finish_confirmation(
        &mut coordinator,
        &mut receipt,
        &root,
        relay.as_ref(),
        expected_identity.map(|_| &engine),
    )?;
    verify_selected_relay(relay.as_ref())?;
    Ok(receipt)
}

pub(super) fn verify_selected_relay(
    relay: Option<&dead::CleanupWitness>,
) -> Result<(), CandidateError> {
    if let Some(witness) = relay {
        witness.verify()?;
    }
    Ok(())
}

fn finish_confirmation(
    coordinator: &mut crate::provider::relay_owner::lifecycle_intent::Coordinator,
    receipt: &mut Receipt,
    root: &std::path::Path,
    relay: Option<&dead::CleanupWitness>,
    retained_engine: Option<&Engine<'_>>,
) -> Result<(), CandidateError> {
    use crate::provider::relay_owner::lifecycle_intent::Phase;
    if coordinator.phase() != Phase::Confirmed || !coordinator.acknowledgement_pending() {
        return Err(refused());
    }
    #[cfg(test)]
    fault_pause(root, &receipt.run, "relay-before-confirmed-receipt")?;
    if receipt
        .relay_cleanup
        .as_ref()
        .ok_or_else(refused)?
        .operation
        != coordinator.operation()
    {
        return Err(refused());
    }
    if let Some(engine) = retained_engine {
        interrupted_start_cleanup::verify_retained_volumes(engine, receipt)?;
    }
    verify_selected_relay(relay)?;
    receipt.relay_cleanup.as_mut().ok_or_else(refused)?.phase =
        cleanup_enrollment::Phase::Confirmed;
    state::write(&root.join("state.json"), receipt)?;
    #[cfg(test)]
    fault_pause(root, &receipt.run, "relay-before-ack")?;
    if let Some(engine) = retained_engine {
        interrupted_start_cleanup::verify_retained_volumes(engine, receipt)?;
    }
    verify_selected_relay(relay)?;
    coordinator.acknowledge()
}

/// Retention requires the caller acknowledgement to be durable. A later operation
/// proves the prior acknowledgement because enrolled confirmation bars rollover.
pub(super) fn require_acknowledged_enrollment(receipt: &Receipt) -> Result<(), CandidateError> {
    use crate::provider::relay_owner::lifecycle_intent::{Inspection, Phase};
    let marker = receipt.relay_cleanup.as_ref().ok_or_else(refused)?;
    if !marker.valid() || marker.phase != cleanup_enrollment::Phase::Confirmed {
        return Err(refused());
    }
    let selected = marker.selection();
    let current = Inspection::load(&marker.control_root, selected.context)?;
    if current.selection.operation != selected.operation {
        return Ok(());
    }
    if current.selection.effect != selected.effect
        || current.phase != Phase::Confirmed
        || current.acknowledgement_pending
    {
        return Err(error(
            "graph_relay_enrollment",
            "Cleanup acknowledgement is incomplete; preserve enrollment evidence.",
        ));
    }
    Ok(())
}

pub(super) fn cleanup_preflight(
    engine: &Engine<'_>,
    receipt: &Receipt,
    root: &std::path::Path,
    remove_data: bool,
) -> Result<(), CandidateError> {
    match fs::symlink_metadata(root.join("state.pending")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => {
            return Err(error(
                "graph_journal_uncertain",
                "Reconcile the graph journal before enrolled cleanup.",
            ));
        }
    }
    let volumes: Vec<&Resource> = receipt
        .resources
        .values()
        .filter(|r| r.kind == Kind::Volume)
        .collect();
    for chunk in volumes.chunks(crate::project::execution::MAX_WAVE_CONCURRENCY) {
        let outcomes: Vec<Result<Option<Value>, CandidateError>> = if chunk.len() == 1 {
            vec![inspect_resource(engine, receipt, chunk[0])]
        } else {
            std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|resource| scope.spawn(|| inspect_resource(engine, receipt, resource)))
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| handle.join().unwrap_or_else(|_| Err(refused())))
                    .collect()
            })
        };
        for (resource, outcome) in chunk.iter().zip(outcomes) {
            let present = outcome?.is_some();
            require_retained_volume(resource, present, remove_data)?;
        }
    }
    Ok(())
}

fn require_retained_volume(
    resource: &Resource,
    present: bool,
    remove_data: bool,
) -> Result<(), CandidateError> {
    if resource.kind != Kind::Volume || remove_data {
        return Ok(());
    }
    match resource.phase.as_str() {
        "created" if !present => Err(error(
            "graph_data_missing",
            "Previously created persistent graph data is missing; cleanup is not confirmed.",
        )),
        "created" | "reserved" | "create-intent" | "absent" => Ok(()),
        _ => Err(refused()),
    }
}
pub(super) fn cleanup_effect(
    receipt: &Receipt,
    boot: &str,
    remove_data: bool,
    environment: &impl Serialize,
) -> Result<[u8; 32], CandidateError> {
    context(&receipt.owner, boot)?;
    let resources = receipt
        .resources
        .iter()
        .map(|(key, resource)| {
            // The cleanup grant selected this name with no acknowledged ID.
            // Keep that selection stable across cleanup's durable observation.
            let selected_id = if resource.has_cleanup_observed_id(&receipt.phase) {
                None
            } else {
                resource.id.as_deref()
            };
            json!([
                key,
                resource.kind,
                resource.name,
                selected_id,
                resource.image
            ])
        })
        .collect::<Vec<_>>();
    let mut effect = json!([
        "hack-graph-relay-cleanup-v3",
        receipt.owner,
        boot,
        receipt.run,
        receipt.namespace,
        receipt.plan_id,
        remove_data,
        resources,
        receipt.environment_attached,
        environment,
        probes::cleanup_identity(receipt)?
    ]);
    if let Some(startup) = receipt.relay_startup.as_ref().filter(|startup| {
        startup.services.values().any(|service| {
            service
                .bindings
                .values()
                .any(|binding| !binding.aliases.is_empty())
        })
    }) {
        let mut routes = Vec::new();
        for (service_name, service) in &startup.services {
            for (binding_name, binding) in &service.bindings {
                let address = dependency_address(binding.slot, &binding.aliases)?;
                routes.push(json!([
                    service_name,
                    service.generation,
                    binding_name,
                    binding.slot,
                    address,
                    binding.port,
                    binding.aliases
                ]));
            }
        }
        effect[0] = json!("hack-graph-relay-cleanup-v4");
        effect
            .as_array_mut()
            .ok_or_else(refused)?
            .push(json!(routes));
    }
    // Preserve the historical cleanup digest when no listener generations were
    // recorded. New receipts bind these pins even for aliasless dependencies.
    let mut listeners = Vec::new();
    if let Some(startup) = &receipt.relay_startup {
        for (service_name, service) in &startup.services {
            for (binding_name, binding) in &service.bindings {
                if let Some(generation) = &binding.endpoint_generation {
                    if !hex(generation, 64) {
                        return Err(refused());
                    }
                    listeners.push(json!([
                        service_name,
                        service.generation,
                        binding_name,
                        binding.slot,
                        generation
                    ]));
                }
            }
        }
    }
    if !listeners.is_empty() {
        effect = json!(["hack-graph-relay-cleanup-listeners-v1", effect, listeners]);
    }
    let outbound = receipt
        .resources
        .iter()
        .filter(|(_, r)| r.outbound)
        .map(|(key, r)| json!([key, r.name, r.outbound]))
        .collect::<Vec<_>>();
    if !outbound.is_empty() {
        effect = json!(["hack-graph-relay-cleanup-network-v1", effect, outbound]);
    }
    let caches = receipt
        .resources
        .iter()
        .filter_map(|(key, resource)| resource.cache.as_ref().map(|cache| json!([key, cache])))
        .collect::<Vec<_>>();
    if !caches.is_empty() {
        // Retain the exact legacy v3/v4 effect inside the new domain; cacheless
        // receipt bytes remain unchanged. Phase is excluded so release can confirm.
        effect = json!(["hack-graph-relay-cleanup-cache-v1", effect, caches]);
    }
    let bytes = serde_json::to_vec(&effect).map_err(|_| refused())?;
    Ok(Sha256::digest(bytes).into())
}
fn cleanup_requires_absence(
    resource: &Resource,
    remove_data: bool,
) -> Result<bool, CandidateError> {
    if remove_data && let Some(cache) = &resource.cache {
        if resource.kind != Kind::Volume
            || resource.phase != "released"
            || !cache.valid()
            || resource.name != cache.name()
        {
            return Err(refused());
        }
        // inspect_resource still independently verifies exact cache ownership if present.
        // A released graph reference is not authority to require/delete shared storage.
        return Ok(false);
    }
    Ok(resource.kind != Kind::Volume || remove_data)
}

pub(super) fn inspect_cleanup(
    candidate: &Candidate,
    engine: &Engine<'_>,
    expected: &Receipt,
    remove_data: bool,
    environment: &super::super::environment_recovery::GraphInventory,
    bridge_selection: &bridges::cleanup::Selection,
) -> Result<[u8; 32], CandidateError> {
    inspect_cleanup_recovery(
        candidate,
        engine,
        expected,
        remove_data,
        environment,
        bridge_selection,
        None,
    )
}
pub(super) fn inspect_cleanup_recovery(
    candidate: &Candidate,
    engine: &Engine<'_>,
    expected: &Receipt,
    remove_data: bool,
    environment: &super::super::environment_recovery::GraphInventory,
    bridge_selection: &bridges::cleanup::Selection,
    host_pin: Option<&super::host_pin_recovery::Witness>,
) -> Result<[u8; 32], CandidateError> {
    inspect_cleanup_selected(
        candidate,
        engine,
        expected,
        remove_data,
        environment,
        bridge_selection,
        SelectedCleanupProof::Existing(host_pin),
    )
}
/// The cleanup observation of a completed dead-owner recovery whose boot has since
/// ended (HACK-2550). Everything is re-observed in the current boot as for
/// [`inspect_cleanup_recovery`]; only the recorded bridge selection is admitted from
/// the boot the recovery ran in (`bridges::cleanup::read_completed_recovery`).
pub(super) fn inspect_cleanup_completed(
    candidate: &Candidate,
    engine: &Engine<'_>,
    expected: &Receipt,
    environment: &super::super::environment_recovery::GraphInventory,
    bridge_selection: &bridges::cleanup::Selection,
) -> Result<[u8; 32], CandidateError> {
    inspect_cleanup_selected(
        candidate,
        engine,
        expected,
        false,
        environment,
        bridge_selection,
        SelectedCleanupProof::Completed,
    )
}
pub(super) fn inspect_cleanup_absence(
    candidate: &Candidate,
    engine: &Engine<'_>,
    expected: &Receipt,
    environment: &super::super::environment_recovery::GraphInventory,
    bridge_selection: &bridges::cleanup::Selection,
    witness: &super::absent_publication_cleanup::Selection,
) -> Result<[u8; 32], CandidateError> {
    inspect_cleanup_selected(
        candidate,
        engine,
        expected,
        false,
        environment,
        bridge_selection,
        SelectedCleanupProof::Absence(witness),
    )
}
enum SelectedCleanupProof<'a> {
    Existing(Option<&'a super::host_pin_recovery::Witness>),
    Absence(&'a super::absent_publication_cleanup::Selection),
    /// A completed dead-owner recovery from an earlier boot: its bridge selection is
    /// checked against the run and the current registry, not the current boot.
    Completed,
}
fn inspect_cleanup_selected(
    candidate: &Candidate,
    engine: &Engine<'_>,
    expected: &Receipt,
    remove_data: bool,
    environment: &super::super::environment_recovery::GraphInventory,
    bridge_selection: &bridges::cleanup::Selection,
    proof: SelectedCleanupProof<'_>,
) -> Result<[u8; 32], CandidateError> {
    let (receipt, root) = archive::load_confirmation(candidate, engine, &expected.run)?;
    match fs::symlink_metadata(root.join("state.pending")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(refused()),
    }
    if receipt.phase
        != if remove_data {
            "removed"
        } else {
            "stopped-data-retained"
        }
        || cleanup_effect(
            &receipt,
            engine.guest().boot_id(),
            remove_data,
            &(environment, bridge_selection),
        )? != cleanup_effect(
            expected,
            engine.guest().boot_id(),
            remove_data,
            &(environment, bridge_selection),
        )?
        || receipt.resources.iter().any(|(key, resource)| {
            expected.resources.get(key).is_none_or(|previous| {
                (resource.cleanup_observed_create || previous.cleanup_observed_create)
                    && resource.id != previous.id
            })
        })
    {
        return Err(refused());
    }
    let mut observations = BTreeMap::new();
    let entries: Vec<(&String, &Resource)> = receipt.resources.iter().collect();
    let parallel = !engine.is_fixture_active();
    let inspect_one = |resource: &Resource| -> Result<Option<Value>, CandidateError> {
        let requires_absence = cleanup_requires_absence(resource, remove_data)?;
        let value = if requires_absence && parallel && resource.id.is_some() {
            // A missing immutable ID does not prove its reserved name is unused.
            // Replacements are refused, never adopted or removed by confirmation.
            let mut by_name = resource.clone();
            by_name.id = None;
            let (id_res, name_res) = std::thread::scope(|scope| {
                let name_handle = scope.spawn(|| inspect_resource(engine, &receipt, &by_name));
                let id_res = inspect_resource(engine, &receipt, resource);
                let name_res = name_handle.join().unwrap_or_else(|_| Err(refused()));
                (id_res, name_res)
            });
            let value = id_res?;
            let by_name_value = name_res?;
            if value.is_some() || by_name_value.is_some() {
                return Err(refused());
            }
            value
        } else {
            let value = inspect_resource(engine, &receipt, resource)?;
            if requires_absence {
                if value.is_some() {
                    return Err(refused());
                }
                // A missing immutable ID does not prove its reserved name is unused.
                // Replacements are refused, never adopted or removed by confirmation.
                let mut by_name = resource.clone();
                by_name.id = None;
                if inspect_resource(engine, &receipt, &by_name)?.is_some() {
                    return Err(refused());
                }
            }
            value
        };
        require_retained_volume(resource, value.is_some(), remove_data)?;
        Ok(value)
    };
    for chunk in entries.chunks(crate::project::execution::MAX_WAVE_CONCURRENCY) {
        let outcomes: Vec<Result<Option<Value>, CandidateError>> = if chunk.len() == 1 || !parallel
        {
            chunk.iter().map(|(_, r)| inspect_one(r)).collect()
        } else {
            std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|(_, resource)| scope.spawn(|| inspect_one(resource)))
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| handle.join().unwrap_or_else(|_| Err(refused())))
                    .collect()
            })
        };
        for ((key, _), outcome) in chunk.iter().zip(outcomes) {
            observations.insert(*key, outcome?);
        }
    }
    let recorded = match proof {
        SelectedCleanupProof::Absence(witness) => {
            bridges::cleanup::read_recovery_absence(engine, &receipt, &root, witness)?
        }
        SelectedCleanupProof::Existing(host_pin) => {
            bridges::cleanup::read_recovery(engine, &receipt, &root, host_pin)?
        }
        SelectedCleanupProof::Completed => {
            bridges::cleanup::read_completed_recovery(engine, &receipt, &root)?
        }
    };
    if &recorded != bridge_selection {
        return Err(refused());
    }
    let verify_bridges = || match proof {
        SelectedCleanupProof::Absence(witness) => bridges::cleanup::verify_recovery_absence(
            candidate,
            engine,
            &receipt,
            bridge_selection,
            witness,
        ),
        SelectedCleanupProof::Existing(host_pin) => bridges::cleanup::verify_recovery(
            candidate,
            engine,
            &receipt,
            bridge_selection,
            host_pin,
        ),
        SelectedCleanupProof::Completed => {
            bridges::cleanup::verify_completed_recovery(candidate, engine, &receipt)
        }
    };
    if parallel {
        let (bridges_res, env_res, probes_res, startup_res) = std::thread::scope(|scope| {
            let env_handle = scope.spawn(|| {
                environment::verify_cleanup(candidate, engine, &receipt, &root, environment)
            });
            let probes_handle = scope.spawn(|| probes::verify_cleanup(engine, &receipt));
            let startup_handle = scope.spawn(|| startup::verify_cleanup(engine, &receipt));
            let bridges_res = verify_bridges();
            let env_res = env_handle.join().unwrap_or_else(|_| Err(refused()));
            let probes_res = probes_handle.join().unwrap_or_else(|_| Err(refused()));
            let startup_res = startup_handle.join().unwrap_or_else(|_| Err(refused()));
            (bridges_res, env_res, probes_res, startup_res)
        });
        bridges_res?;
        env_res?;
        probes_res?;
        startup_res?;
    } else {
        verify_bridges()?;
        environment::verify_cleanup(candidate, engine, &receipt, &root, environment)?;
        probes::verify_cleanup(engine, &receipt)?;
        startup::verify_cleanup(engine, &receipt)?;
    }
    engine.guest().verify()?;
    let bytes = serde_json::to_vec(&json!([
        "hack-graph-relay-cleanup-observation-v3",
        receipt,
        observations,
        bridge_selection,
        environment
    ]))
    .map_err(|_| refused())?;
    Ok(Sha256::digest(bytes).into())
}

fn generation(
    receipt: &Receipt,
    boot: &str,
    resource: &Resource,
    value: &Value,
) -> Result<[u8; 32], CandidateError> {
    if receipt.phase != "ready-observed" || resource.phase != "started" {
        return Err(refused());
    }
    inspected_generation(receipt, boot, resource, value)
}
pub(super) fn inspected_generation(
    receipt: &Receipt,
    boot: &str,
    resource: &Resource,
    value: &Value,
) -> Result<[u8; 32], CandidateError> {
    if value["State"]["Running"] != true {
        return Err(refused());
    }
    inspected_identity_generation(receipt, boot, resource, value)
}
/// Only a successfully exited container can supply a terminal relay identity.
/// The caller additionally checks declared Completed readiness and exact StartedAt.
pub(super) fn inspected_completed_generation(
    receipt: &Receipt,
    boot: &str,
    resource: &Resource,
    value: &Value,
) -> Result<[u8; 32], CandidateError> {
    if value["State"]["Running"] != false
        || value["State"]["Status"] != "exited"
        || value["State"]["Pid"] != 0
        || value["State"]["ExitCode"] != 0
        || value["State"]["Dead"] != false
        || value["State"]["OOMKilled"] != false
    {
        return Err(refused());
    }
    inspected_identity_generation(receipt, boot, resource, value)
}
fn inspected_identity_generation(
    receipt: &Receipt,
    boot: &str,
    resource: &Resource,
    value: &Value,
) -> Result<[u8; 32], CandidateError> {
    context(&receipt.owner, boot)?;
    if resource.kind != Kind::Container
        || resource.id.as_deref() != value["Id"].as_str()
        || !resource.id.as_deref().is_some_and(|id| hex(id, 64))
        || resource.image.as_deref() != value["Image"].as_str()
        || value["State"]["Dead"] == true
        || value["State"]["OOMKilled"] == true
    {
        return Err(refused());
    }
    let started = value["State"]["StartedAt"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 64
                && !s.starts_with("0001-")
                && !s.bytes().any(|b| b.is_ascii_control())
        })
        .ok_or_else(refused)?;
    let encoded = serde_json::to_vec(&json!([
        "hack-graph-host-relay-v1",
        receipt.owner,
        boot,
        receipt.run,
        receipt.namespace,
        receipt.plan_id,
        resource.key,
        resource.id,
        resource.image,
        started
    ]))
    .map_err(|_| refused())?;
    let generation: [u8; 32] = Sha256::digest(encoded).into();
    if generation == [0; 32] {
        return Err(refused());
    }
    Ok(generation)
}

/// A short-lived verified service selection holding the actual runtime mutation lease.
/// Registration consumes it and releases the lease before the relay reactor runs.
/// This is not private
/// guest provisioning or retirement-hook integration; no daemon is started here.
pub struct HostRelayService<'a> {
    engine: Engine<'a>,
    candidate: &'a Candidate,
    run: String,
    service: String,
    context: Context,
    generation: [u8; 32],
    scope: GraphScope,
}
impl<'a> HostRelayService<'a> {
    pub fn observe(
        candidate: &'a Candidate,
        run: &str,
        service: &str,
    ) -> Result<Self, CandidateError> {
        let engine = Engine::connect(candidate)?;
        let (context, generation) = select(candidate, &engine, run, service)?;
        Ok(Self {
            engine,
            candidate,
            run: run.into(),
            service: service.into(),
            context,
            generation,
            scope: graph_scope(context, run)?,
        })
    }
    pub fn context(&self) -> Context {
        self.context
    }
    /// Recheck graph/container evidence immediately before creating a grant. The
    /// owner must use the exact verified runtime/boot scope; host identity is checked
    /// again by RelayOwner::register. No caller-supplied service digest is accepted.
    pub fn register(
        self,
        owner: &mut RelayOwner,
        endpoint: HostEndpoint,
    ) -> Result<Grant, CandidateError> {
        self.register_binding(owner, "default", endpoint)
    }
    pub fn scope(&self) -> GraphScope {
        self.scope
    }
    /// Register one named host dependency. Names distinguish grants, not routes or
    /// secrets; provisioning must bind them to reviewed configuration separately.
    pub fn register_binding(
        self,
        owner: &mut RelayOwner,
        binding: &str,
        endpoint: HostEndpoint,
    ) -> Result<Grant, CandidateError> {
        let identity = binding_identity(self.generation, binding)?;
        let (context, generation) = select(self.candidate, &self.engine, &self.run, &self.service)?;
        if !owner.matches_context(context)
            || context.runtime != self.context.runtime
            || context.boot != self.context.boot
            || generation != self.generation
        {
            return Err(refused());
        }
        self.engine.guest().verify()?;
        owner.register_graph(self.scope, identity, endpoint)
    }
}
pub(super) fn graph_scope(context: Context, run: &str) -> Result<GraphScope, CandidateError> {
    if !hex(run, 32) {
        return Err(refused());
    }
    let mut hash = Sha256::new();
    hash.update(b"Hack graph relay scope v1\0");
    hash.update(context.runtime);
    hash.update(run.as_bytes());
    GraphScope::new(context, hash.finalize().into())
}
pub(super) fn binding_identity(
    service: [u8; 32],
    binding: &str,
) -> Result<[u8; 32], CandidateError> {
    if binding.is_empty()
        || binding.len() > 128
        || !binding
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
    {
        return Err(refused());
    }
    let mut hash = Sha256::new();
    hash.update(b"Hack graph relay dependency v1\0");
    hash.update(service);
    hash.update(binding.as_bytes());
    Ok(hash.finalize().into())
}

/// Bind named listener routes to the grant while preserving legacy aliasless identities.
pub(super) fn named_binding_identity(
    service: [u8; 32],
    name: &str,
    binding: &startup::Binding,
) -> Result<[u8; 32], CandidateError> {
    let legacy = binding_identity(service, name)?;
    let base = if binding.aliases.is_empty() {
        legacy
    } else {
        if binding.port == 0 {
            return Err(refused());
        }
        let address = dependency_address(binding.slot, &binding.aliases)?;
        let bytes = serde_json::to_vec(&json!([
            "hack-graph-relay-named-dependency-v1",
            legacy,
            binding.slot,
            address,
            binding.port,
            binding.aliases,
        ]))
        .map_err(|_| refused())?;
        Sha256::digest(bytes).into()
    };
    match &binding.endpoint_generation {
        None => Ok(base),
        Some(generation) if hex(generation, 64) => {
            let bytes = serde_json::to_vec(&json!([
                "hack-graph-relay-listener-dependency-v1",
                base,
                binding.slot,
                generation
            ]))
            .map_err(|_| refused())?;
            Ok(Sha256::digest(bytes).into())
        }
        Some(_) => Err(refused()),
    }
}

fn select(
    candidate: &Candidate,
    engine: &Engine<'_>,
    run: &str,
    service: &str,
) -> Result<(Context, [u8; 32]), CandidateError> {
    let (receipt, root) = load(candidate, engine, run)?;
    // Any interrupted graph transition must be reconciled, not adopted as a grant.
    match fs::symlink_metadata(root.join("state.pending")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(refused()),
    }
    let resource = receipt
        .resources
        .get(&format!("container:{service}"))
        .ok_or_else(refused)?;
    let value = inspect_resource(engine, &receipt, resource)?.ok_or_else(refused)?;
    let boot = engine.guest().boot_id();
    let generation = generation(&receipt, boot, resource, &value)?;
    engine.guest().verify()?;
    Ok((context(&receipt.owner, boot)?, generation))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (Receipt, Resource, Value) {
        let receipt: Receipt = serde_json::from_value(json!({"version":1,"run":"a".repeat(32),"owner":"b".repeat(32),"namespace":"c".repeat(64),"plan_id":"d".repeat(64),"phase":"ready-observed","readiness":{},"resources":{}})).unwrap();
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
            key: "web".into(),
            name: "owned-web".into(),
            id: Some("e".repeat(64)),
            cleanup_observed_create: false,
            image: Some(format!("sha256:{}", "f".repeat(64))),
            phase: "started".into(),
            amd64_emulation: None,
        };
        let value = json!({"Id":resource.id,"Image":resource.image,"State":{"Running":true,"StartedAt":"2026-09-17T00:00:00Z"}});
        (receipt, resource, value)
    }
    #[test]
    fn cleanup_grant_preserves_unacknowledged_id_and_binds_acknowledged_id() {
        let (mut original, mut resource, _) = fixture();
        let observed_id = resource.id.take();
        resource.phase = "create-intent".into();
        original.set_phase("preparing");
        original.resources.insert("container:web".into(), resource);
        let inventory = json!([]);
        let grant = cleanup_effect(&original, "boot", false, &inventory).unwrap();

        let mut current = original.clone();
        current.set_phase("cleanup-intent");
        let resource = current.resources.get_mut("container:web").unwrap();
        resource.id = observed_id;
        resource.cleanup_observed_create = true;
        assert_eq!(
            cleanup_effect(&current, "boot", false, &inventory).unwrap(),
            grant
        );

        current.set_phase("stopped-data-retained");
        current.resources.get_mut("container:web").unwrap().phase = "absent".into();
        assert_eq!(
            cleanup_effect(&current, "boot", false, &inventory).unwrap(),
            grant
        );
        current
            .resources
            .get_mut("container:web")
            .unwrap()
            .cleanup_observed_create = false;
        let known_grant = cleanup_effect(&current, "boot", false, &inventory).unwrap();
        assert_ne!(known_grant, grant);
        current.resources.get_mut("container:web").unwrap().id = Some("9".repeat(64));
        assert_ne!(
            cleanup_effect(&current, "boot", false, &inventory).unwrap(),
            known_grant
        );
    }

    #[test]
    fn cleanup_confirmation_compares_observed_ids_even_when_grants_match() {
        let fixture = super::super::retained_startup::tests::Fixture::new();
        let candidate = &fixture.candidate;
        let engine = Engine::receipt_only_fixture(candidate).unwrap();
        let boot = engine.guest().boot_id();
        let mut expected = fixture.receipt();
        expected
            .resources
            .get_mut("container:web")
            .unwrap()
            .cleanup_observed_create = true;
        let environment =
            environment::cleanup_inventory(candidate, &engine, &expected, &fixture.graph())
                .unwrap();
        let bridges = serde_json::from_value(json!({
            "version":1,"owner":expected.owner,"boot":boot,"run":expected.run,
            "plan":expected.plan_id,"capacity":0,"serial":0,"selected":{}
        }))
        .unwrap();
        let path = fixture.graph().join("state.json");
        let check =
            || inspect_cleanup(candidate, &engine, &expected, false, &environment, &bridges);
        state::write(&path, &expected).unwrap();
        // The receipt check passed and the first engine verification refused the fixture.
        assert_eq!(check().unwrap_err().code, "process_identity_unavailable");

        let mut disk = expected.clone();
        disk.resources.get_mut("container:web").unwrap().id = Some("9".repeat(64));
        let inventory = (&environment, &bridges);
        assert_eq!(
            cleanup_effect(&disk, boot, false, &inventory).unwrap(),
            cleanup_effect(&expected, boot, false, &inventory).unwrap()
        );
        state::write(&path, &disk).unwrap();
        assert_eq!(check().unwrap_err().code, refused().code);
    }

    #[test]
    fn retained_container_restart_and_new_boot_invalidate_service_identity() {
        let (receipt, resource, mut value) = fixture();
        let first = generation(&receipt, "boot-1", &resource, &value).unwrap();
        value["State"]["StartedAt"] = json!("2026-09-17T00:01:00Z");
        assert_ne!(
            first,
            generation(&receipt, "boot-1", &resource, &value).unwrap()
        );
        assert_ne!(
            generation(&receipt, "boot-1", &resource, &value).unwrap(),
            generation(&receipt, "boot-2", &resource, &value).unwrap()
        );
    }
    #[test]
    fn different_graph_service_and_container_cannot_share_identity() {
        let (mut receipt, mut resource, mut value) = fixture();
        let first = generation(&receipt, "boot", &resource, &value).unwrap();
        receipt.run = "9".repeat(32);
        let second = generation(&receipt, "boot", &resource, &value).unwrap();
        assert_ne!(first, second);
        resource.key = "worker".into();
        let third = generation(&receipt, "boot", &resource, &value).unwrap();
        assert_ne!(second, third);
        resource.id = Some("8".repeat(64));
        value["Id"] = json!(resource.id);
        assert_ne!(
            third,
            generation(&receipt, "boot", &resource, &value).unwrap()
        );
    }
    #[test]
    fn uncertain_or_stopped_service_cannot_create_identity() {
        let (receipt, resource, value) = fixture();
        for state in [
            json!({"Running":false,"StartedAt":"2026-09-17T00:00:00Z"}),
            json!({"Running":true,"StartedAt":"0001-01-01T00:00:00Z"}),
            json!({"Running":true,"StartedAt":"2026-09-17T00:00:00Z","Dead":true}),
            json!({"Running":true,"StartedAt":"2026-09-17T00:00:00Z","OOMKilled":true}),
        ] {
            let mut changed = value.clone();
            changed["State"] = state;
            assert!(generation(&receipt, "boot", &resource, &changed).is_err());
        }
        let mut changed = value.clone();
        changed["Id"] = json!("9".repeat(64));
        assert!(generation(&receipt, "boot", &resource, &changed).is_err());
        let mut changed = receipt.clone();
        changed.phase = "restarting".into();
        assert!(generation(&changed, "boot", &resource, &value).is_err());
        let mut changed = resource.clone();
        changed.phase = "start-intent".into();
        assert!(generation(&receipt, "boot", &changed, &value).is_err());
    }
    #[test]
    fn named_dependencies_and_service_restarts_have_distinct_bindings() {
        let first = binding_identity([1; 32], "search.internal").unwrap();
        assert_ne!(
            first,
            binding_identity([1; 32], "database.internal").unwrap()
        );
        assert_ne!(first, binding_identity([2; 32], "search.internal").unwrap());
        for invalid in [
            "",
            "search INTERNAL",
            "Search",
            "../secret/value",
            "secret\n",
            &"a".repeat(129),
        ] {
            assert!(binding_identity([1; 32], invalid).is_err());
        }
    }
    #[test]
    fn cleanup_identity_binds_data_policy_plan_runtime_and_boot() {
        let (mut receipt, _, _) = fixture();
        let baseline = cleanup_effect(&receipt, "boot-1", false, &json!([])).unwrap();
        assert_ne!(
            baseline,
            cleanup_effect(&receipt, "boot-1", true, &json!([])).unwrap()
        );
        assert_ne!(
            baseline,
            cleanup_effect(&receipt, "boot-2", false, &json!([])).unwrap()
        );
        receipt.plan_id = "1".repeat(64);
        assert_ne!(
            baseline,
            cleanup_effect(&receipt, "boot-1", false, &json!([])).unwrap()
        );
        receipt.plan_id = "d".repeat(64);
        receipt.owner = "2".repeat(32);
        assert_ne!(
            baseline,
            cleanup_effect(&receipt, "boot-1", false, &json!([])).unwrap()
        );
    }

    #[test]
    fn cleanup_identity_binds_environment_inventory_and_marker() {
        let (mut receipt, _, _) = fixture();
        let before = cleanup_effect(&receipt, "boot", false, &json!(["allocation-a"])).unwrap();
        assert_ne!(
            before,
            cleanup_effect(&receipt, "boot", false, &json!([])).unwrap()
        );
        receipt.environment_attached = true;
        assert_ne!(
            before,
            cleanup_effect(&receipt, "boot", false, &json!(["allocation-a"])).unwrap()
        );
    }

    #[test]
    fn cleanup_identity_preserves_retirement_but_rejects_changed_or_missing_probe() {
        let (mut receipt, resource, _) = fixture();
        receipt.resources.insert("container:web".into(), resource);
        receipt.probes.insert(
            "web".into(),
            probes::Probe {
                config: super::super::super::http_probe::HttpProbe {
                    port: 8080,
                    path: "/".into(),
                    interval_ms: 1000,
                    timeout_ms: 100,
                    retries: 1,
                    start_period_ms: 0,
                    start_interval_ms: None,
                    policy: None,
                },
                allocation: "1".repeat(32),
                generation: "2".repeat(32),
                binary: format!("/storage/hack-native-http-probe/{}", "3".repeat(64)),
                uid: 0,
                gid: 0,
                exec_id: None,
                started_ms: 0,
                phase: "reserved".into(),
                start_interval_argv: true,
            },
        );
        let before = cleanup_effect(&receipt, "boot", false, &json!([])).unwrap();
        receipt.probes.get_mut("web").unwrap().phase = "retired".into();
        assert_eq!(
            before,
            cleanup_effect(&receipt, "boot", false, &json!([])).unwrap()
        );
        receipt.probes.get_mut("web").unwrap().generation = "4".repeat(32);
        assert_ne!(
            before,
            cleanup_effect(&receipt, "boot", false, &json!([])).unwrap()
        );
        receipt.probes.clear();
        assert_ne!(
            before,
            cleanup_effect(&receipt, "boot", false, &json!([])).unwrap()
        );
    }

    fn startup_fixture(aliases: Vec<String>) -> startup::Startup {
        startup::Startup {
            control_generation: None,
            control_only: false,
            guest_root: None,
            control_root: "/private/tmp/owned-fixture".into(),
            artifact: "a".repeat(64),
            services: BTreeMap::from([(
                "web".into(),
                startup::Service {
                    generation: "b".repeat(32),
                    bindings: BTreeMap::from([(
                        "search".into(),
                        startup::Binding {
                            endpoint_generation: None,
                            slot: 0,
                            port: 443,
                            aliases,
                            process: None,
                        },
                    )]),
                    phase: startup::Phase::Prepared,
                    started_at: None,
                },
            )]),
        }
    }
    #[test]
    fn retained_listener_generation_changes_grants_and_cleanup_authority() {
        for aliases in [vec![], vec!["search.example".into()]] {
            let (mut receipt, _, _) = fixture();
            receipt.relay_startup = Some(startup_fixture(aliases));
            let initial = cleanup_effect(&receipt, "boot", false, &json!([])).unwrap();
            let binding =
                receipt.relay_startup.as_ref().unwrap().services["web"].bindings["search"].clone();
            let legacy = named_binding_identity([1; 32], "search", &binding).unwrap();
            let mut pinned = binding.clone();
            pinned.endpoint_generation = Some("1".repeat(64));
            let first = named_binding_identity([1; 32], "search", &pinned).unwrap();
            assert_ne!(legacy, first);
            receipt
                .relay_startup
                .as_mut()
                .unwrap()
                .services
                .get_mut("web")
                .unwrap()
                .bindings
                .insert("search".into(), pinned.clone());
            let first_cleanup = cleanup_effect(&receipt, "boot", false, &json!([])).unwrap();
            assert_ne!(initial, first_cleanup);
            pinned.endpoint_generation = Some("2".repeat(64));
            assert_ne!(
                first,
                named_binding_identity([1; 32], "search", &pinned).unwrap()
            );
            receipt
                .relay_startup
                .as_mut()
                .unwrap()
                .services
                .get_mut("web")
                .unwrap()
                .bindings
                .insert("search".into(), pinned.clone());
            assert_ne!(
                first_cleanup,
                cleanup_effect(&receipt, "boot", false, &json!([])).unwrap()
            );
            pinned.endpoint_generation = None;
            assert_eq!(
                legacy,
                named_binding_identity([1; 32], "search", &pinned).unwrap()
            );
            receipt
                .relay_startup
                .as_mut()
                .unwrap()
                .services
                .get_mut("web")
                .unwrap()
                .bindings
                .insert("search".into(), pinned);
            assert_eq!(
                initial,
                cleanup_effect(&receipt, "boot", false, &json!([])).unwrap()
            );
        }
    }

    #[test]
    fn named_grant_identity_binds_alias_slot_address_and_port() {
        let startup = startup_fixture(vec!["search.example".into()]);
        let binding = &startup.services["web"].bindings["search"];
        let before = named_binding_identity([1; 32], "search", binding).unwrap();
        for changed in [
            startup::Binding {
                aliases: vec!["other.example".into()],
                ..binding.clone()
            },
            startup::Binding {
                slot: 1,
                ..binding.clone()
            },
            startup::Binding {
                port: 8443,
                ..binding.clone()
            },
        ] {
            assert_ne!(
                before,
                named_binding_identity([1; 32], "search", &changed).unwrap()
            );
        }
        let legacy = startup::Binding {
            aliases: vec![],
            ..binding.clone()
        };
        assert_eq!(
            named_binding_identity([1; 32], "search", &legacy).unwrap(),
            binding_identity([1; 32], "search").unwrap()
        );
    }
    #[test]
    fn named_cleanup_evidence_rejects_changed_routes_but_preserves_legacy_digest() {
        let (mut receipt, _, _) = fixture();
        let legacy = cleanup_effect(&receipt, "boot", false, &json!([])).unwrap();
        receipt.relay_startup = Some(startup_fixture(vec![]));
        assert_eq!(
            legacy,
            cleanup_effect(&receipt, "boot", false, &json!([])).unwrap()
        );
        receipt.relay_startup = Some(startup_fixture(vec!["search.example".into()]));
        let named = cleanup_effect(&receipt, "boot", false, &json!([])).unwrap();
        assert_ne!(legacy, named);
        for field in ["aliases", "slot", "port", "generation", "missing"] {
            let mut changed = receipt.clone();
            let service = changed
                .relay_startup
                .as_mut()
                .unwrap()
                .services
                .get_mut("web")
                .unwrap();
            let binding = service.bindings.get_mut("search").unwrap();
            match field {
                "aliases" => binding.aliases = vec!["other.example".into()],
                "slot" => binding.slot = 1,
                "port" => binding.port = 8443,
                "generation" => service.generation = "c".repeat(32),
                _ => service.bindings.clear(),
            }
            assert_ne!(
                named,
                cleanup_effect(&changed, "boot", false, &json!([])).unwrap()
            );
        }
        let startup = receipt.relay_startup.as_mut().unwrap();
        startup.guest_root = Some((1, 2));
        startup.services.get_mut("web").unwrap().phase = startup::Phase::Released;
        assert_eq!(
            named,
            cleanup_effect(&receipt, "boot", false, &json!([])).unwrap()
        );
    }

    #[test]
    fn enrolled_cleanup_releases_shared_cache_and_binds_full_cache_identity() {
        let (mut receipt, mut resource, _) = fixture();
        resource.kind = Kind::Volume;
        resource.id = None;
        resource.image = None;
        resource.phase = "created".into();
        let cache = dependency_cache::CacheBinding {
            scope: "1".repeat(64),
            fingerprint: "2".repeat(64),
            image: format!("sha256:{}", "3".repeat(64)),
        };
        resource.name = cache.name();
        // Legacy effect must differ even when resource name already has cache-like shape.
        receipt
            .resources
            .insert("volume:web".into(), resource.clone());
        let legacy = cleanup_effect(&receipt, "boot", true, &json!([])).unwrap();
        resource.cache = Some(cache);
        receipt
            .resources
            .insert("volume:web".into(), resource.clone());
        let initial = cleanup_effect(&receipt, "boot", true, &json!([])).unwrap();
        assert_ne!(legacy, initial);
        assert!(cleanup_requires_absence(&resource, true).is_err());
        assert!(!cleanup_requires_absence(&resource, false).unwrap());
        resource.phase = "released".into();
        assert!(!cleanup_requires_absence(&resource, true).unwrap());
        receipt
            .resources
            .insert("volume:web".into(), resource.clone());
        assert_eq!(
            initial,
            cleanup_effect(&receipt, "boot", true, &json!([])).unwrap()
        );
        for field in ["scope", "fingerprint", "image"] {
            let mut changed = receipt.clone();
            let cache = changed
                .resources
                .get_mut("volume:web")
                .unwrap()
                .cache
                .as_mut()
                .unwrap();
            match field {
                "scope" => cache.scope = "4".repeat(64),
                "fingerprint" => cache.fingerprint = "5".repeat(64),
                _ => cache.image = format!("sha256:{}", "6".repeat(64)),
            }
            assert_ne!(
                initial,
                cleanup_effect(&changed, "boot", true, &json!([])).unwrap()
            );
        }
        resource.cache = None;
        assert!(cleanup_requires_absence(&resource, true).unwrap());
    }

    #[test]
    fn enrolled_cleanup_cannot_confirm_missing_created_data() {
        let (_, mut resource, _) = fixture();
        resource.kind = Kind::Volume;
        resource.phase = "created".into();
        assert!(require_retained_volume(&resource, false, false).is_err());
        assert!(require_retained_volume(&resource, true, false).is_ok());
        assert!(require_retained_volume(&resource, false, true).is_ok());
        for phase in ["reserved", "create-intent", "absent"] {
            resource.phase = phase.into();
            assert!(require_retained_volume(&resource, false, false).is_ok());
        }
        for phase in ["uncertain", "started", "restart-reserved"] {
            resource.phase = phase.into();
            assert!(require_retained_volume(&resource, false, false).is_err());
        }
    }

    #[test]
    fn owner_scope_is_domain_separated_and_boot_specific() {
        let one = context(&"a".repeat(32), "boot-1").unwrap();
        let two = context(&"a".repeat(32), "boot-2").unwrap();
        assert_eq!(one.runtime, two.runtime);
        assert_ne!(one.boot, two.boot);
        let owner = RelayOwner::new(
            one,
            crate::provider::relay_owner::OwnerLimits {
                registrations: 1,
                controls: 1,
                relay: crate::provider::relay_loop::Limits {
                    max_flows: 1,
                    connect_timeout: Duration::from_secs(1),
                    idle_timeout: Duration::from_secs(1),
                },
            },
        )
        .unwrap();
        assert!(owner.matches_context(one));
        assert!(!owner.matches_context(two));
        assert_ne!(
            one.runtime,
            context(&"b".repeat(32), "boot-1").unwrap().runtime
        );
        assert!(context("bad", "boot").is_err());
        assert!(context(&"a".repeat(32), "").is_err());
    }
}

#[cfg(test)]
mod live_tests;
