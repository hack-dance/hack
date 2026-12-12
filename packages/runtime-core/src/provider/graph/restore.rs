use super::*;

/// Recreate acknowledged, removed compute around the same verified named data. This is explicit
/// execution of the unchanged reviewed graph, not replay of an interrupted attempt.
pub fn restore(candidate: &Candidate, options: RunOptions<'_>) -> Result<Receipt, CandidateError> {
    let inputs = project::inputs::compile(
        candidate,
        PlanOptions {
            branch: options.project.branch,
            project: options.project.project,
            compose_file: options.project.compose_file,
            profiles: options.project.profiles,
        },
        options.expected_plan,
        options.non_secret_values,
    )?;
    restore_inputs(
        candidate,
        options,
        inputs,
        BTreeMap::new(),
        false,
        None,
        None,
    )
}
/// Explicit fresh delivery after completed cleanup; retained intents never supply or renew values.
pub fn restore_with_environment(
    candidate: &Candidate,
    options: RunOptions<'_>,
    managed: &BTreeMap<String, BTreeMap<String, String>>,
    lifetime: Duration,
) -> Result<Receipt, CandidateError> {
    restore_with_environment_until(candidate, options, managed, environment_deadline(lifetime)?)
}
/// Fresh delivery retaining the private ingress deadline through compilation and staging.
/// This never extends an existing lease or authorizes replay of interrupted cleanup.
pub(crate) fn restore_with_environment_until(
    candidate: &Candidate,
    options: RunOptions<'_>,
    managed: &BTreeMap<String, BTreeMap<String, String>>,
    deadline: std::time::Instant,
) -> Result<Receipt, CandidateError> {
    let (inputs, environments) = compile_environment_inputs_until(
        candidate,
        &options,
        managed,
        &ManagedFiles::new(),
        deadline,
    )?;
    restore_inputs(candidate, options, inputs, environments, true, None, None)
}
/// Retains the existing control-only foreground driver for owner checks at every
/// execution boundary; this does not replay dependency setup or create a new owner.
#[cfg(target_os = "macos")]
pub(super) fn restore_with_foreground(
    candidate: &Candidate,
    options: RunOptions<'_>,
    managed: &BTreeMap<String, BTreeMap<String, String>>,
    files: &ManagedFiles,
    deadline: std::time::Instant,
    runtime: &mut HostRelayRuntime,
) -> Result<Receipt, CandidateError> {
    let (inputs, environments) =
        compile_environment_inputs_until(candidate, &options, managed, files, deadline)?;
    restore_inputs(
        candidate,
        options,
        inputs,
        environments,
        true,
        Some(runtime),
        None,
    )
}
pub(super) struct FreshOwnerRestore<'a> {
    pub identity: NormalizedInputIdentity,
    pub generation: &'a str,
    pub deadline: std::time::Instant,
    #[cfg(target_os = "macos")]
    pub verify_publication: &'a dyn Fn() -> Result<(), CandidateError>,
}
#[cfg(all(test, target_os = "macos"))]
pub(super) fn restore_normalized_foreground(
    candidate: &Candidate,
    options: NormalizedRunOptions<'_>,
    managed: ManagedInput<'_>,
    deadline: std::time::Instant,
    runtime: &mut HostRelayRuntime,
    generation: &str,
    verify_publication: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<Receipt, CandidateError> {
    let (managed, files) = (managed.values, managed.files);
    startup::Driver::check_cancelled(runtime)?;
    check_environment_deadline(deadline)?;
    let compiled = compile_normalized_inputs(candidate, &options, managed)?;
    restore_normalized_foreground_compiled(
        candidate,
        options,
        compiled,
        files,
        deadline,
        runtime,
        generation,
        verify_publication,
    )
}
#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
pub(super) fn restore_normalized_foreground_compiled(
    candidate: &Candidate,
    options: NormalizedRunOptions<'_>,
    compiled: project::inputs::ScopedExecutionInputs,
    files: &ManagedFiles,
    deadline: std::time::Instant,
    runtime: &mut HostRelayRuntime,
    generation: &str,
    verify_publication: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<Receipt, CandidateError> {
    startup::Driver::check_cancelled(runtime)?;
    check_environment_deadline(deadline)?;
    project::inputs::verify_normalized_inputs(candidate, options.compose, &compiled)?;
    let identity = NormalizedInputIdentity {
        namespace: compiled.executable.review.plan.namespace.clone(),
        original_compose_sha256: options.compose.expected_compose_sha256.into(),
        normalized_compose_sha256: compiled.executable.review.plan.compose_sha256.clone(),
    };
    let environments = pending_environments(&compiled, files, deadline)?;
    check_environment_deadline(deadline)?;
    restore_inputs(
        candidate,
        options.run,
        compiled.executable,
        environments,
        true,
        Some(runtime),
        Some(FreshOwnerRestore {
            identity,
            generation,
            deadline,
            verify_publication,
        }),
    )
}
fn verify_fresh(
    receipt: &Receipt,
    plan: &str,
    fresh: &FreshOwnerRestore<'_>,
    generation: &str,
) -> Result<(), CandidateError> {
    verify_fresh_change(receipt, plan, fresh, generation, None)
}

fn verify_fresh_change(
    receipt: &Receipt,
    plan: &str,
    fresh: &FreshOwnerRestore<'_>,
    generation: &str,
    change: Option<&hostname_change::Verified>,
) -> Result<(), CandidateError> {
    if !hex(fresh.generation, 64)
        || generation != fresh.generation
        || (receipt.normalized_input.as_ref() != Some(&fresh.identity)
            && !change.is_some_and(|change| change.matches_fresh(receipt, &fresh.identity)))
        || ((plan != receipt.input_plan_id.as_deref().unwrap_or(&receipt.plan_id))
            && receipt
                .source
                .as_ref()
                .and_then(|binding| binding.shared_contract.as_ref())
                .is_none())
    {
        return Err(error(
            "graph_restore_refused",
            "Stopped restore selection or normalized input changed; no graph effects were started.",
        ));
    }
    Ok(())
}
/// Binds the stopped selection to current boot and exact observed retained data.
/// Existing receipts identify managed volumes by name/labels; this additionally
/// fences replacement between explicit selection and restoration.
fn volume_projection_entry(
    resource: &Resource,
    projection: &Value,
) -> Result<(String, String, String), CandidateError> {
    let directory = projection["directory"]
        .as_str()
        .ok_or_else(|| error("graph_receipt", "Volume identity unavailable."))?;
    use sha2::{Digest, Sha256};
    // Keep the persisted tuple shape; its middle field is now a stable
    // inspection digest. Legacy timestamp selections deliberately mismatch.
    let fingerprint = format!(
        "{:x}",
        crate::Hex(Sha256::digest(
            serde_json::to_vec(&projection["inspected"])
                .map_err(|_| error("graph_receipt", "Volume identity unavailable."))?
        ))
    );
    Ok((resource.name.clone(), fingerprint, directory.to_owned()))
}

pub(super) fn observed_volumes(
    engine: &Engine<'_>,
    receipt: &Receipt,
) -> Result<BTreeMap<String, (String, String, String)>, CandidateError> {
    let mut retained = Vec::new();
    for (key, resource) in &receipt.resources {
        if resource.kind != Kind::Volume {
            continue;
        }
        if !plan_reconcile::retained_volume(resource) {
            if resource.cache.is_none()
                && volume_identity::observe(engine, receipt, resource)?.is_some()
            {
                return Err(error(
                    "graph_resource_exists",
                    "A never-created volume name already resolves; it will not be adopted.",
                ));
            }
            continue;
        }
        retained.push((key, resource));
    }
    let resources = retained.iter().map(|(_, r)| *r).collect::<Vec<_>>();
    let projections = volume_identity::observe_retained_batch(engine, receipt, &resources)?;
    let mut volumes = BTreeMap::new();
    for ((key, resource), projection) in retained.into_iter().zip(projections) {
        volumes.insert(key.clone(), volume_projection_entry(resource, &projection)?);
    }
    Ok(volumes)
}

/// Fresh restore, quiescent-dependency recovery and source-device rebind all
/// select through this function, so an absent retained volume reports the
/// documented `graph_data_missing` refusal rather than an identity failure.
#[cfg(test)]
pub(super) fn observed_volumes_with(
    receipt: &Receipt,
    mut observe: impl FnMut(&Resource) -> Result<Option<Value>, CandidateError>,
) -> Result<BTreeMap<String, (String, String, String)>, CandidateError> {
    let mut volumes = BTreeMap::new();
    for (key, resource) in &receipt.resources {
        if resource.kind != Kind::Volume {
            continue;
        }
        if !plan_reconcile::retained_volume(resource) {
            // Never created: it holds no data, and an existing name is not adopted.
            // A not-yet-selected dependency cache is shared and content-addressed:
            // admission adopts it by labels or creates it, as a fresh graph does.
            if resource.cache.is_none() && observe(resource)?.is_some() {
                return Err(error(
                    "graph_resource_exists",
                    "A never-created volume name already resolves; it will not be adopted.",
                ));
            }
            continue;
        }
        let projection = observe(resource)?
            .ok_or_else(|| error("graph_data_missing", "Retained volume is missing."))?;
        volumes.insert(key.clone(), volume_projection_entry(resource, &projection)?);
    }
    Ok(volumes)
}

pub(super) fn restore_generation(
    engine: &Engine<'_>,
    receipt: &Receipt,
) -> Result<String, CandidateError> {
    use sha2::{Digest, Sha256};
    let volumes = observed_volumes(engine, receipt)?;
    let bytes = serde_json::to_vec(&(receipt, engine.guest().boot_id(), &volumes))
        .map_err(|_| error("graph_receipt", "Restore selection unavailable."))?;
    Ok(format!("{:x}", crate::Hex(Sha256::digest(bytes))))
}

#[cfg(target_os = "macos")]
pub(super) fn restore_generation_with_source_rebind(
    engine: &Engine<'_>,
    receipt: &Receipt,
    selected: Option<&super::source_device_rebind::Selected>,
) -> Result<String, CandidateError> {
    use sha2::{Digest, Sha256};
    let original = restore_generation(engine, receipt)?;
    let Some(selected) = selected else {
        return Ok(original);
    };
    let bytes = serde_json::to_vec(&(
        "hack-graph-restore-source-device-rebind-v1",
        original,
        selected.raw_sha256(),
    ))
    .map_err(|_| error("graph_receipt", "Restore selection unavailable."))?;
    Ok(format!("{:x}", crate::Hex(Sha256::digest(bytes))))
}
fn restore_inputs(
    candidate: &Candidate,
    options: RunOptions<'_>,
    inputs: project::inputs::ExecutionInputs,
    environments: BTreeMap<String, super::super::environment::PendingEnvironment>,
    redelivery: bool,
    mut startup: Option<&mut dyn startup::Driver>,
    fresh: Option<FreshOwnerRestore<'_>>,
) -> Result<Receipt, CandidateError> {
    if options.timeout.is_zero() || options.timeout > Duration::from_secs(600) {
        return Err(error("graph_budget", "Invalid restore timeout."));
    }
    // Nothing above has effects, and acquisition admits nothing: wait out a concurrent
    // read-only holder of the lease (the inspection behind `hack ps`) within the restore
    // budget instead of failing the restore, as graph startup does. Cancellation stops
    // the wait before admission.
    #[cfg(target_os = "macos")]
    let engine = {
        let budget = std::time::Instant::now() + options.timeout;
        let deadline = fresh
            .as_ref()
            .map_or(budget, |fresh| fresh.deadline.min(budget));
        Engine::connect_until(candidate, deadline, || {
            startup
                .as_ref()
                .is_some_and(|driver| driver.check_cancelled().is_err())
        })?
    };
    #[cfg(not(target_os = "macos"))]
    let engine = Engine::connect(candidate)?;
    if engine.guest().profile() != super::super::Profile::Development {
        return Err(error(
            "graph_profile",
            "Restore requires the development VM profile.",
        ));
    }
    let (mut receipt, root) = load(candidate, &engine, options.run_id)?;
    #[cfg(target_os = "macos")]
    let source_rebind = super::source_device_rebind::select(&engine, &receipt, &root)?;
    #[cfg(target_os = "macos")]
    if source_rebind.is_some() && fresh.is_none() {
        return Err(error(
            "graph_source_device_rebind",
            "Source-device continuity requires a new foreground restore owner.",
        ));
    }
    // A changed reviewed plan that strict replay cannot restore is reconciled:
    // compute is recreated from the review and retained data reattached by identity.
    let reconcile = if let Some(fresh) = &fresh {
        #[cfg(target_os = "macos")]
        let rebinding = source_rebind.is_some();
        #[cfg(not(target_os = "macos"))]
        let rebinding = false;
        plan_reconcile::applies(
            &receipt,
            &inputs.review.plan_id,
            &inputs.review.plan,
            &fresh.identity,
            rebinding,
        )
        .then(|| plan_reconcile::prepare(&inputs.review.plan, &receipt, &fresh.identity))
        .transpose()?
    } else {
        None
    };
    let hostname_change = if let Some(fresh) = fresh.as_ref().filter(|_| reconcile.is_none()) {
        #[cfg(target_os = "macos")]
        let source_receipt = source_rebind
            .as_ref()
            .map_or(&receipt, |selected| selected.source_receipt());
        #[cfg(not(target_os = "macos"))]
        let source_receipt = &receipt;
        let change = hostname_change::prepare(
            &engine,
            &inputs.review.plan,
            source_receipt,
            &fresh.identity,
        )?;
        if change.is_some()
            && (!options.shared_source
                || options.live_source
                || !options.non_secret_values.is_empty())
        {
            return Err(error(
                "graph_hostname_change",
                "Hostname changes require the same normalized shared-source mode without external execution substitutions.",
            ));
        }
        change
    } else {
        None
    };
    if let Some(fresh) = &fresh {
        #[cfg(target_os = "macos")]
        let generation =
            restore_generation_with_source_rebind(&engine, &receipt, source_rebind.as_ref())?;
        #[cfg(not(target_os = "macos"))]
        let generation = restore_generation(&engine, &receipt)?;
        if let Some(proof) = &reconcile {
            proof.verify_fresh(&receipt, &fresh.identity, fresh.generation, &generation)?;
        } else if let Some(change) = &hostname_change {
            verify_fresh_change(
                &receipt,
                &inputs.review.plan_id,
                fresh,
                &generation,
                Some(change),
            )?;
        } else {
            // A source-independent review of the exact retained Compose input
            // replays under the retained plan; resource bindings are rechecked below.
            let plan = if normalized::source_independent_review(&receipt, &inputs.review.plan) {
                receipt.input_plan_id.as_deref().unwrap_or(&receipt.plan_id)
            } else {
                &inputs.review.plan_id
            };
            verify_fresh(&receipt, plan, fresh, &generation)?;
        }
    } else {
        normalized::require_file_replay(&receipt)?;
    }
    if let Some(driver) = startup.as_ref() {
        driver.validate_inputs(&inputs)?;
    }

    initializer_cache::require_resolved(&receipt)?;
    cleanup_enrollment::retention(&root, &receipt)?;
    if fresh.is_none()
        && let Some(driver) = startup.as_mut()
    {
        driver.verify(&engine, &mut receipt, &root)?;
    }
    if !redelivery {
        environment::require_replay_supported(&receipt)?;
    }
    if root.join("state.pending").exists()
        || root.join("state.pending").is_symlink()
        || receipt.phase != "stopped-data-retained"
        || (reconcile.is_none() && receipt.readiness != *options.readiness)
    {
        return Err(error(
            "graph_restore_refused",
            "Restore requires completed ordinary cleanup and the unchanged plan and readiness goals.",
        ));
    }
    super::super::source_job::check_reservations(&engine)?;
    #[cfg(target_os = "macos")]
    let source_receipt = source_rebind
        .as_ref()
        .map_or(&receipt, |selected| selected.source_receipt());
    #[cfg(not(target_os = "macos"))]
    let source_receipt = &receipt;
    let ordinary_source =
        crate::timings::measure_candidate(crate::timings::Step::GraphSourcePrepare, None, |_| {
            if reconcile.is_some() {
                // Exactly what a fresh admission of this review would select: dependency
                // caches name a publication that must match the current project contents
                // (verified by the same mode checks); other graphs name none.
                if options.live_source {
                    return Err(error(
                        "graph_plan_reconcile",
                        "Reconciliation selects no live source.",
                    ));
                }
                source::prepare_mode(
                    candidate,
                    &engine,
                    &inputs.review.plan,
                    options.source_revision,
                    false,
                    options.shared_source,
                )
            } else if hostname_change.is_none() {
                source::prepare_replay(
                    &engine,
                    &inputs,
                    source_receipt,
                    options.source_revision,
                    options.live_source,
                    options.shared_source,
                    options.non_secret_values,
                )
            } else {
                let cached = inputs
                    .review
                    .plan
                    .services
                    .values()
                    .any(|service| service.active && service.dependency_cache.is_some());
                if options.source_revision
                    != cached
                        .then(|| {
                            receipt
                                .source
                                .as_ref()
                                .map(|binding| binding.revision.as_str())
                        })
                        .flatten()
                {
                    return Err(error(
                        "graph_hostname_change",
                        "Hostname change must retain the original cache source revision.",
                    ));
                }
                Ok(None)
            }
        })?;
    let source = hostname_change
        .as_ref()
        .map(|change| &change.source)
        .or(ordinary_source.as_ref());
    let projected_input = inputs.review.plan_id.clone();
    let current_layout =
        (reconcile.is_none() && receipt.input_plan_id.is_some()).then_some(&receipt);
    let mut prepared = config::prepare_with_ownership(
        inputs,
        options.readiness,
        options.run_id,
        engine.guest().incarnation(),
        source,
        config::DeliveryOptions {
            environment: !environments.is_empty(),
            dependency_hosts: fresh.is_some(),
            routing_enrolled: options.routing_enrolled,
            loopback_ports: options.loopback_ports,
        },
        current_layout,
    )?;
    let projection = if let Some(proof) = &reconcile {
        Some(proof.project(&mut prepared, &receipt)?)
    } else {
        if let Some(change) = &hostname_change {
            config::retain_hostname_change_ownership(&mut prepared, &receipt, change)?;
        } else {
            config::retain_replay_ownership(&mut prepared, &receipt)?;
        }
        if prepared.namespace != receipt.namespace
            || !hostname_change.as_ref().map_or_else(
                || same_resource_bindings(&prepared.resources, &receipt.resources),
                |change| change.matches_resources(&prepared.resources, &receipt),
            )
        {
            return Err(error(
                "graph_receipt",
                "Restore resources differ from the reviewed graph.",
            ));
        }
        None
    };
    if let Some(projection) = &projection {
        // Routes of the reconciled graph are preflighted like a hostname change;
        // foreground launch rechecks every claim atomically.
        let hostnames: BTreeSet<String> = projection
            .resources
            .values()
            .filter_map(|resource| resource.routing.as_ref())
            .flat_map(|route| route.hostnames.iter().cloned())
            .collect();
        if !hostnames.is_empty() {
            super::super::publication::check_hostname_change(
                candidate,
                &receipt.owner,
                &receipt.run,
                &hostnames,
            )?;
        }
    }
    check_network_intent(&engine, &prepared.resources)?;
    admission::check(candidate, &engine, Some(options.run_id), &prepared.configs)?;
    let (mut wrapped, mut file_owners) = private_services(&environments);
    let dependency_processes = startup
        .as_ref()
        .map(|driver| driver.process_services())
        .unwrap_or_default();
    for name in &dependency_processes {
        file_owners.remove(name);
        wrapped.insert(name.clone());
    }
    let inspect_targets: Vec<(&Resource, bool)> = receipt
        .resources
        .values()
        .filter(|resource| !(resource.kind == Kind::Volume && fresh.is_some()))
        .flat_map(|resource| {
            let needs_by_name = resource.kind != Kind::Volume && resource.id.is_some();
            std::iter::once((resource, false)).chain(needs_by_name.then_some((resource, true)))
        })
        .collect();
    let run_inspect_targets = || -> Vec<Result<bool, CandidateError>> {
        let mut inspect_results: Vec<Result<bool, CandidateError>> =
            Vec::with_capacity(inspect_targets.len());
        for chunk in inspect_targets.chunks(execution::MAX_WAVE_CONCURRENCY) {
            let batch: Vec<Result<bool, CandidateError>> = if chunk.len() == 1 {
                let (resource, by_name) = chunk[0];
                let target = if by_name {
                    let mut cloned = resource.clone();
                    cloned.id = None;
                    Some(cloned)
                } else {
                    None
                };
                vec![
                    inspect_resource(&engine, &receipt, target.as_ref().unwrap_or(resource))
                        .map(|value| value.is_some()),
                ]
            } else {
                std::thread::scope(|scope| {
                    let handles: Vec<_> = chunk
                        .iter()
                        .map(|&(resource, by_name)| {
                            let engine_ref = &engine;
                            let receipt_ref = &receipt;
                            scope.spawn(move || {
                                if by_name {
                                    let mut cloned = resource.clone();
                                    cloned.id = None;
                                    inspect_resource(engine_ref, receipt_ref, &cloned)
                                        .map(|value| value.is_some())
                                } else {
                                    inspect_resource(engine_ref, receipt_ref, resource)
                                        .map(|value| value.is_some())
                                }
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|handle| {
                            handle.join().unwrap_or_else(|_| {
                                Err(error(
                                    "graph_restore_refused",
                                    "Restore resource inspect worker panicked.",
                                ))
                            })
                        })
                        .collect()
                })
            };
            inspect_results.extend(batch);
        }
        inspect_results
    };
    let (expected_environment, inspect_results) = if !engine.is_fixture_active() {
        // Overlap read-only guest capacity check, image inspection, and prior-resource
        // absence inspection under the continuously held engine lease while preserving
        // strict preflight_capacity -> verify_images -> validate_dependency_processes ->
        // inspect_targets error precedence.
        let (preflight_res, images_res, inspect_results) = std::thread::scope(|scope| {
            let preflight_handle = (!environments.is_empty()).then(|| {
                let guest = engine.guest();
                let count = environments.len();
                scope.spawn(move || super::super::environment::preflight_capacity(guest, count))
            });
            let inspect_handle = scope.spawn(run_inspect_targets);
            let images_res =
                crate::timings::measure_candidate(crate::timings::Step::ImageInspect, None, |_| {
                    verify_images(
                        &engine,
                        &prepared.resources,
                        &mut prepared.configs,
                        &wrapped,
                        &file_owners,
                        Some(&mut prepared.default_health_cadence),
                    )
                });
            let preflight_res = match preflight_handle {
                Some(handle) => handle.join().unwrap_or_else(|_| {
                    Err(error(
                        "environment_capacity",
                        "Environment preflight worker panicked.",
                    ))
                }),
                None => Ok(()),
            };
            let inspect_results = inspect_handle.join().unwrap_or_else(|_| {
                vec![Err(error(
                    "graph_restore_refused",
                    "Restore resource inspect worker panicked.",
                ))]
            });
            (preflight_res, images_res, inspect_results)
        });
        preflight_res?;
        let expected_environment = images_res?;
        super::validate_dependency_processes(&prepared.configs, &dependency_processes)?;
        (expected_environment, inspect_results)
    } else {
        if !environments.is_empty() {
            super::super::environment::preflight_capacity(engine.guest(), environments.len())?;
        }
        let expected_environment =
            crate::timings::measure_candidate(crate::timings::Step::ImageInspect, None, |_| {
                verify_images(
                    &engine,
                    &prepared.resources,
                    &mut prepared.configs,
                    &wrapped,
                    &file_owners,
                    Some(&mut prepared.default_health_cadence),
                )
            })?;
        super::validate_dependency_processes(&prepared.configs, &dependency_processes)?;
        let inspect_results = run_inspect_targets();
        (expected_environment, inspect_results)
    };
    let mut cursor = inspect_results.into_iter();
    for resource in receipt.resources.values() {
        if resource.kind == Kind::Volume {
            // Fresh restores verify every retained and never-created volume through
            // `restore_generation*` below, after preflight and before any effect.
            if fresh.is_some() {
                continue;
            }
            let present = cursor.next().expect("volume inspect result")?;
            if plan_reconcile::retained_volume(resource) && !present {
                return Err(error(
                    "graph_data_missing",
                    "Retained volume is missing; restore will not recreate it.",
                ));
            }
            if !plan_reconcile::retained_volume(resource) && resource.cache.is_none() && present {
                return Err(error(
                    "graph_resource_exists",
                    "A never-created volume name already resolves; it will not be adopted.",
                ));
            }
        } else {
            let present = cursor.next().expect("resource inspect result")?;
            let by_name_result = if resource.id.is_some() {
                Some(cursor.next().expect("by-name inspect result"))
            } else {
                None
            };
            if resource.phase != "absent" || present || by_name_result.transpose()? == Some(true) {
                return Err(error(
                    "graph_restore_refused",
                    "Restore requires confirmed absence of every prior container and network.",
                ));
            }
        }
    }
    validate_private_delivery(&prepared.configs, &environments)?;
    if let Some(fresh) = &fresh {
        check_environment_deadline(fresh.deadline)?;
        // The provider lease does not fence direct engine or guest changes: a
        // retained volume replaced during source and image preflight must not be
        // attached under the earlier selection. One batched volume read.
        #[cfg(target_os = "macos")]
        let generation =
            restore_generation_with_source_rebind(&engine, &receipt, source_rebind.as_ref())?;
        #[cfg(not(target_os = "macos"))]
        let generation = restore_generation(&engine, &receipt)?;
        if generation != fresh.generation {
            return Err(error(
                "graph_restore_refused",
                "Retained restore selection changed before effects.",
            ));
        }
    }
    if let Some(driver) = startup.as_ref() {
        driver.check_cancelled()?;
    }
    source::verify_cache_scope(source, options.project.project)?;
    #[cfg(target_os = "macos")]
    super::source_device_rebind::verify_cache_scope_origin(candidate, &receipt)?;
    #[cfg(target_os = "macos")]
    if let Some(fresh) = &fresh {
        super::absent_publication_cleanup::archive_retired_rebind_under(
            candidate,
            &engine,
            &receipt,
            fresh.verify_publication,
        )?;
    }
    // Retain the complete acknowledged old generation before replacing its
    // boot-bound dependency owner. Historical cleanup is verified in its own context.
    if fresh.is_some() {
        #[cfg(target_os = "macos")]
        if let Some(selected) = &source_rebind {
            selected.reverify(&engine)?;
        }
        super::restore_history::retain(&root, &receipt)?;
        #[cfg(target_os = "macos")]
        if let Some(selected) = &source_rebind {
            selected.apply_to_new_attempt(&mut receipt)?;
        }
        receipt.relay_startup = None;
        receipt.relay_cleanup = None;
    } else {
        if let Some(mut marker) = receipt.relay_cleanup.clone() {
            super::restore_history::retain(&root, &receipt)?;
            marker.phase = cleanup_enrollment::Phase::Dormant;
            receipt.relay_cleanup = Some(marker);
            state::write(&root.join("state.json"), &receipt)?;
        }
    }
    // Recheck retirement under the same engine guard before creating fresh allocations.
    let cleanup_slots = environment::cleanup_slots(candidate, &engine, &receipt)?;
    super::super::environment_recovery::retire_slots_parallel(
        candidate,
        engine.guest(),
        &cleanup_slots,
        &|| Ok(()),
    )?;
    // Bindings of the retired generations, captured before fresh resources replace them.
    let retired_history = environment::bound_containers(&receipt);
    // Overlap disjoint idempotent guest helper checks (`launcher::publish` and `probes::fresh`)
    // before mutating per-graph history or shutdown state on disk.
    let (launcher, probe_states) = if !environments.is_empty() && !prepared.probes.is_empty() {
        let (launcher_path, probes) = overlap_pair(
            !engine.is_fixture_active(),
            || launcher::publish(&engine),
            || probes::fresh(&engine, &prepared.configs, prepared.probes),
            || error("graph_probe_storage", "Probe publish worker panicked."),
        )?;
        (Some(launcher_path), probes)
    } else {
        let launcher = if environments.is_empty() {
            None
        } else {
            Some(launcher::publish(&engine)?)
        };
        let probe_states = probes::fresh(&engine, &prepared.configs, prepared.probes)?;
        (launcher, probe_states)
    };
    if fresh.is_none() && receipt.relay_cleanup.is_none() {
        super::restore_history::retain(&root, &receipt)?;
    }
    // All prior compute was inspected absent above and its receipt is retained.
    // Reset stop observations before projection drops keys or recreates instances.
    shutdown::rebase_stopped(&engine, &root, &receipt)?;
    // The complete previous attempt is retained above; current failure evidence
    // belongs only to this newly admitted generation.
    if let Some(change) = &hostname_change {
        change.apply(&mut receipt)?;
    }
    let reconciled = projection.is_some();
    if let (Some(proof), Some(projection)) = (&reconcile, projection) {
        proof.apply(
            &mut receipt,
            projection,
            options.readiness,
            ordinary_source
                .as_ref()
                .map(|inputs| inputs.binding.clone()),
        )?;
        if receipt.input_plan_id.is_some() {
            receipt.input_plan_id = Some(projected_input);
        }
    }
    receipt.startup_failure = None;
    receipt.probes = probe_states;
    receipt.set_phase("restoring");
    if !reconciled {
        for (key, resource) in &mut receipt.resources {
            if resource.kind != Kind::Volume {
                *resource = prepared.resources[key].clone();
            }
        }
    }
    let mut session = Session {
        startup,
        engine,
        root,
        receipt,
        configs: prepared.configs,
        default_health_cadence: prepared.default_health_cadence,
        expected_environment,
        probe_findings: BTreeMap::new(),
        restarting: false,
        fresh_cache_completion: false,
        cache_initializers: BTreeMap::new(),
        environments,
        leases: BTreeMap::new(),
        launcher,
        below_goal: Vec::new(),
    };
    // A fresh driver's prepare validates its prospective enrollment before its
    // first durable write. Keep the acknowledged stopped receipt authoritative
    // until that boundary, so pre-admission failure can retire the new owner.
    if fresh.is_none() {
        session.save()?;
    }
    #[cfg(test)]
    if fresh.is_none() {
        session.fault_pause("restore-intent")?;
    }
    let result = (|| {
        #[cfg(target_os = "macos")]
        if let Some(selected) = &source_rebind {
            selected.reverify(&session.engine)?;
        }
        // A redelivery restore committed its restoring receipt (relay marker dormant) above; a
        // fresh owner's prepare commits its own enrollment. Only then is the acknowledged
        // stopped receipt, whose cleanup effect binds the environment inventory, superseded.
        let mut superseded = fresh.is_none();
        if fresh.is_some()
            && let Some(driver) = session.startup.as_mut()
        {
            driver.prepare(
                &session.engine,
                &mut session.receipt,
                &session.root,
                &mut session.configs,
            )?;
            superseded = true;
        }
        // The restoring receipt is committed: the previous start's record is superseded.
        super::startup_failure::clear_after_started(&session.root)?;
        // Every prior slot was re-retired under this lease and each prior container is absent:
        // compact that history before the new generation allocates, so restore and the next
        // cleanup scan only active allocations. A refusal retains the records.
        if superseded && let Some(containers) = &retired_history {
            environment::compact_history(
                candidate,
                &session.engine,
                &session.receipt.run,
                containers,
            );
        }
        crate::timings::measure_candidate(
            crate::timings::Step::GraphCreateResources,
            None,
            |_| session.create_resources(true),
        )?;
        let changes = session.engine_changes();
        execution::run_with_wait(&prepared.graph, &mut session, options.timeout, |interval| {
            changes.wait(interval)
        })
    })();
    if let Err(failure) = result {
        session.record_after_started(&failure);
        retain_restore_failure(
            &session.root,
            &mut session.receipt,
            fresh.is_some(),
            session
                .startup
                .as_ref()
                .is_none_or(|driver| driver.admission_started()),
        )?;
        return Err(failure);
    }
    Ok(session.receipt)
}

pub(super) fn retain_restore_failure(
    root: &std::path::Path,
    receipt: &mut Receipt,
    fresh: bool,
    admitted: bool,
) -> Result<(), CandidateError> {
    if fresh && !admitted {
        return Ok(());
    }
    if super::has_pending_journal(root)? {
        return Ok(());
    }
    receipt.set_phase("failed-retained");
    state::write(&root.join("state.json"), receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest;
    use std::{path::Path, time::Instant};

    #[test]
    fn hostname_restore_requires_fresh_proof_and_exact_retained_generation() {
        let (_fixture, receipt, proof) = hostname_change::tests::transition();
        let mut next = receipt.clone();
        proof.apply(&mut next).unwrap();
        let generation = "1".repeat(64);
        let fresh = FreshOwnerRestore {
            identity: next.normalized_input.unwrap(),
            generation: &generation,
            deadline: Instant::now() + Duration::from_secs(30),
            #[cfg(target_os = "macos")]
            verify_publication: &|| Ok(()),
        };
        let reviewed = "8".repeat(64);
        assert!(verify_fresh(&receipt, &reviewed, &fresh, &generation).is_err());
        verify_fresh_change(&receipt, &reviewed, &fresh, &generation, Some(&proof)).unwrap();
        // Rollback may review the original ownership plan; provenance still needs proof.
        verify_fresh_change(
            &receipt,
            &receipt.plan_id,
            &fresh,
            &generation,
            Some(&proof),
        )
        .unwrap();
        assert!(
            verify_fresh_change(&receipt, &reviewed, &fresh, &"2".repeat(64), Some(&proof))
                .is_err()
        );
        let mut replaced = receipt.clone();
        replaced.owner = "c".repeat(32);
        assert!(
            verify_fresh_change(&replaced, &reviewed, &fresh, &generation, Some(&proof)).is_err()
        );
        let mut altered = fresh;
        altered.identity.normalized_compose_sha256 = "7".repeat(64);
        assert!(
            verify_fresh_change(&receipt, &reviewed, &altered, &generation, Some(&proof)).is_err()
        );
    }

    #[test]
    fn fresh_normalized_restore_requires_exact_plan_provenance_and_selection() {
        let identity = NormalizedInputIdentity {
            namespace: "c".repeat(64),
            original_compose_sha256: "e".repeat(64),
            normalized_compose_sha256: "f".repeat(64),
        };
        let receipt:Receipt=serde_json::from_value(json!({"version":1,"run":"a".repeat(32),"owner":"b".repeat(32),"namespace":"c".repeat(64),"plan_id":"d".repeat(64),"phase":"stopped-data-retained","readiness":{},"resources":{},"normalized_input":identity})).unwrap();
        let generation = "1".repeat(64);
        let mut fresh = FreshOwnerRestore {
            identity: identity.clone(),
            generation: &generation,
            deadline: Instant::now() + Duration::from_secs(30),
            #[cfg(target_os = "macos")]
            verify_publication: &|| Ok(()),
        };
        verify_fresh(&receipt, &receipt.plan_id, &fresh, &generation).unwrap();
        assert!(verify_fresh(&receipt, &"2".repeat(64), &fresh, &generation).is_err());
        assert!(verify_fresh(&receipt, &receipt.plan_id, &fresh, &"3".repeat(64)).is_err());
        for field in [0, 1, 2] {
            fresh.identity = identity.clone();
            match field {
                0 => fresh.identity.namespace = "4".repeat(64),
                1 => fresh.identity.original_compose_sha256 = "4".repeat(64),
                _ => fresh.identity.normalized_compose_sha256 = "4".repeat(64),
            };
            assert!(verify_fresh(&receipt, &receipt.plan_id, &fresh, &generation).is_err());
        }
        assert!(normalized::require_file_replay(&receipt).is_err());
    }
    #[test]
    fn changed_plan_requires_a_retained_shared_contract_before_any_restore_effect() {
        let identity = NormalizedInputIdentity {
            namespace: "c".repeat(64),
            original_compose_sha256: "e".repeat(64),
            normalized_compose_sha256: "f".repeat(64),
        };
        let mut receipt: Receipt = serde_json::from_value(json!({
            "version":1,"run":"a".repeat(32),"owner":"b".repeat(32),
            "namespace":"c".repeat(64),"plan_id":"d".repeat(64),
            "phase":"stopped-data-retained","readiness":{},"resources":{},
            "normalized_input":identity,
        }))
        .unwrap();
        let generation = "1".repeat(64);
        let fresh = FreshOwnerRestore {
            identity: identity.clone(),
            generation: &generation,
            deadline: Instant::now() + Duration::from_secs(30),
            #[cfg(target_os = "macos")]
            verify_publication: &|| Ok(()),
        };
        let changed = "2".repeat(64);
        assert!(verify_fresh(&receipt, &changed, &fresh, &generation).is_err());
        receipt.source = Some(serde_json::from_value(json!({
            "shared": {
                "project":"/tmp/fixture","guest_path":format!("/mnt/hack-projects/{:x}", crate::Hex(sha2::Sha256::digest(b"/tmp/fixture"))),
                "device":1,"inode":1,"unfiltered_source":true
            },
            "shared_contract": {
                "version":1,
                "execution_sha256":"1".repeat(64),
                "policy_sha256":"2".repeat(64),
                "cache_inputs_sha256":"3".repeat(64),
                "mount_roots_sha256":"4".repeat(64)
            },
            "revision":"5".repeat(64),
            "archive_sha256":"6".repeat(64),
            "selection_sha256":"7".repeat(64)
        }))
        .unwrap());
        // This first gate only permits the under-lease semantic and source checks to run.
        verify_fresh(&receipt, &changed, &fresh, &generation).unwrap();
        receipt.source.as_mut().unwrap().shared_contract = None;
        assert!(verify_fresh(&receipt, &changed, &fresh, &generation).is_err());
    }
    #[test]
    fn fresh_prepare_refusal_preserves_acknowledged_stopped_receipt() {
        let fixture = super::super::tests::Fixture::new();
        let mut receipt: Receipt = serde_json::from_value(json!({
            "version":1,"run":"a".repeat(32),"owner":"b".repeat(32),
            "namespace":"c".repeat(64),"plan_id":"d".repeat(64),
            "phase":"stopped-data-retained","readiness":{},"resources":{}
        }))
        .unwrap();
        let path = fixture.0.join("state.json");
        state::write(&path, &receipt).unwrap();
        let stopped = fs::read(&path).unwrap();
        receipt.phase = "restoring".into();
        retain_restore_failure(&fixture.0, &mut receipt, true, false).unwrap();
        assert_eq!(fs::read(&path).unwrap(), stopped);
        assert!(!fixture.0.join("state.pending").exists());
        retain_restore_failure(&fixture.0, &mut receipt, true, true).unwrap();
        let failed: Receipt = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(failed.phase, "failed-retained");
        assert_ne!(fs::read(&path).unwrap(), stopped);
    }

    fn refused_before_effects(deadline: Option<Instant>, lifetime: Duration, expected: &str) {
        let fixture = super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&fixture.0).unwrap();
        let public = BTreeMap::new();
        let readiness = BTreeMap::new();
        let managed = BTreeMap::from([(
            "app".into(),
            BTreeMap::from([("TOKEN".into(), "synthetic-private-input".into())]),
        )]);
        // Deliberately absent project and provider state: deadline/feature admission
        // must refuse before compilation or an Engine connection can have effects.
        let options = RunOptions {
            live_source: false,
            shared_source: false,
            release_initializer_cache: std::collections::BTreeSet::new(),
            routing_enrolled: false,
            loopback_ports: false,
            project: PlanOptions {
                branch: None,
                project: &fixture.0,
                compose_file: Path::new("absent.yaml"),
                profiles: &[],
            },
            expected_plan: &"a".repeat(64),
            source_revision: None,
            non_secret_values: &public,
            readiness: &readiness,
            run_id: &"b".repeat(32),
            timeout: Duration::from_secs(30),
        };
        let result = match deadline {
            Some(deadline) => {
                restore_with_environment_until(&candidate, options, &managed, deadline)
            }
            None => restore_with_environment(&candidate, options, &managed, lifetime),
        };
        assert_eq!(result.unwrap_err().code, expected);
        assert!(!candidate.state_root.exists());
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 0);
    }

    #[test]
    #[cfg(feature = "environment-launcher")]
    fn ingress_deadline_is_not_refreshed_and_over_budget_refuses_before_effects() {
        for deadline in [
            Instant::now() - Duration::from_secs(1),
            Instant::now() + Duration::from_secs(301),
        ] {
            refused_before_effects(Some(deadline), Duration::ZERO, "environment_expired");
        }
    }

    #[test]
    fn duration_api_retains_lifetime_bounds_before_effects() {
        for lifetime in [Duration::ZERO, Duration::from_secs(301)] {
            refused_before_effects(None, lifetime, "environment_input");
        }
    }

    #[test]
    #[cfg(feature = "environment-launcher")]
    fn valid_deadline_stale_plan_refuses_before_engine_effects() {
        let checkout = super::super::tests::Fixture::new();
        let project = super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&checkout.0).unwrap();
        let path = project.0.join("compose.yaml");
        let document = |command: &str| json!({"services":{"app":{"image":format!("example.invalid/app@sha256:{}", "a".repeat(64)),"network_mode":"none","entrypoint":["/bin/true"],"command":[command],"environment":{"TOKEN":null}}}});
        fs::write(&path, serde_json::to_vec(&document("before")).unwrap()).unwrap();
        let project_options = || PlanOptions {
            branch: None,
            project: &project.0,
            compose_file: Path::new("compose.yaml"),
            profiles: &[],
        };
        let review = project::plan(&candidate, project_options()).unwrap();
        fs::write(&path, serde_json::to_vec(&document("after")).unwrap()).unwrap();
        let public = BTreeMap::new();
        let readiness = BTreeMap::new();
        let managed = BTreeMap::from([(
            "app".into(),
            BTreeMap::from([("TOKEN".into(), "synthetic-private-input".into())]),
        )]);
        let failure = restore_with_environment_until(
            &candidate,
            RunOptions {
                live_source: false,
                shared_source: false,
                release_initializer_cache: std::collections::BTreeSet::new(),
                routing_enrolled: false,
                loopback_ports: false,
                project: project_options(),
                expected_plan: &review.plan_id,
                source_revision: None,
                non_secret_values: &public,
                readiness: &readiness,
                run_id: &"b".repeat(32),
                timeout: Duration::from_secs(30),
            },
            &managed,
            Instant::now() + Duration::from_secs(120),
        )
        .unwrap_err();
        assert_eq!(failure.code, "execution_plan_changed");
        assert!(!candidate.state_root.exists());
        assert_eq!(fs::read_dir(&checkout.0).unwrap().count(), 0);
    }

    #[test]
    #[cfg(not(feature = "environment-launcher"))]
    fn ingress_delivery_without_launcher_refuses_before_effects() {
        refused_before_effects(
            Some(Instant::now() + Duration::from_secs(120)),
            Duration::ZERO,
            "environment_launcher_disabled",
        );
    }
}
