//! Explicit foreground lifetime; discovery is not authority to recover a dead owner.
use super::{
    Candidate, CandidateError, Engine, HostRelayRuntime, Kind, Receipt, RunOptions, startup,
};
use crate::error::StopFailuresDiagnostic;
use crate::timings::{self, Outcome, Step};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    time::{Duration, Instant},
};
mod dependency_refresh;
pub mod jobs;
#[cfg(all(test, feature = "environment-launcher"))]
mod native_test;
pub(in crate::provider::graph) mod publishers;
pub(in crate::provider::graph) mod redelivery;
pub use dependency_refresh::request as refresh_dependencies_request;
pub use dependency_refresh::request_checked as refresh_dependencies_request_checked;
#[cfg(all(test, feature = "native-config-plan"))]
mod frontend_watch_tests;
#[cfg(all(test, feature = "native-stream-relay"))]
mod lifetime_tests;
mod retained_data;
mod service_start;
pub(in crate::provider::graph) mod signals;
#[cfg(target_os = "macos")]
pub use service_start::CombinedInput as CombinedExtensionInput;
pub use service_start::request as extend_request;
#[cfg(test)]
mod tests;
pub(in crate::provider::graph) mod transport;
use super::owner_loop::{Action, OwnerLoop};
pub(in crate::provider::graph) use transport::DeadOwner;
pub(in crate::provider::graph) use transport::retire_recovered_publisher as retire_publisher_path;
use transport::{Publication, WireRequest};
/// Answers the owner's transport while the start loop runs (see
/// `startup::StartupRequests`): a status request with the on-disk receipt's phase
/// (`runtime_verified: false`, `runtime_error: "graph_starting"`: nothing is verified
/// mid-start); a stop with data retained is held, and cancels the start; any other
/// request is refused with `graph_starting`, to be retried after ready.
struct StartupServer {
    listener: std::os::unix::net::UnixListener,
    root: std::path::PathBuf,
    run: String,
    owner: String,
    stop: std::rc::Rc<std::cell::RefCell<Option<std::os::unix::net::UnixStream>>>,
    client: Option<transport::AppendClientWatch>,
    ports: Vec<Value>,
}
impl startup::StartupRequests for StartupServer {
    fn serve(&mut self) -> bool {
        // A few connections per check, each read with a short timeout, so one slow
        // client delays the start loop by at most about a second per connection.
        for _ in 0..4 {
            if self.stop.borrow().is_some() {
                break;
            }
            let Ok((mut stream, _)) = self.listener.accept() else {
                break;
            };
            if transport::peer(&stream).is_err() || stream.set_nonblocking(false).is_err() {
                continue;
            }
            let Ok(request) = transport::read_request(&stream, Duration::from_secs(1)) else {
                continue;
            };
            if request.run != self.run || !request.exclusive() {
                continue;
            }
            if service_start::refuse_legacy_append(&mut stream, &request) {
                continue;
            }
            let plain = request.restore.is_none()
                && request.job.is_none()
                && request.refresh_dependencies.is_none()
                && request.extend.is_none();
            let reply = match request.remove_data {
                Some(false) if plain && (!request.cancel_append || self.client.is_some()) => {
                    *self.stop.borrow_mut() = Some(stream);
                    break;
                }
                None if plain => self.status(),
                _ => json!({"ok":false,"run":self.run,"code":"graph_starting"}),
            };
            let _ = transport::write(&mut stream, &reply, Duration::from_secs(1));
        }
        self.stop.borrow().is_some()
            || self
                .client
                .as_ref()
                .is_some_and(transport::AppendClientWatch::disconnected)
    }
}
impl StartupServer {
    fn status(&self) -> Value {
        let receipt = super::load_at(self.root.clone(), &self.run, &self.owner)
            .map(|(receipt, _)| receipt)
            .and_then(|receipt| Ok((redelivery::generation(&receipt)?, receipt)));
        match receipt {
            Ok((generation, receipt)) => json!({"ok":true,"run":receipt.run,"phase":receipt.phase,
                "plan":receipt.plan_id,"generation":generation,"foreground_alive":true,
                "runtime_verified":false,"runtime_error":"graph_starting","publisher_ports":self.ports,
                "extending":receipt.extending}),
            Err(error) => json!({"ok":false,"run":self.run,"code":error.code}),
        }
    }
}
/// Answer a stop held during the start with the cleanup's result, as after ready.
fn reply_stop(
    stop: Option<std::os::unix::net::UnixStream>,
    cleaned: Result<&Receipt, &'static str>,
    run: &str,
) {
    let Some(mut stream) = stop else { return };
    let reply = match cleaned {
        Ok(cleaned) => json!({"ok":true,"run":cleaned.run,"phase":cleaned.phase,"receipt":cleaned}),
        Err(code) => json!({"ok":false,"run":run,"code":code}),
    };
    let _ = transport::write(&mut stream, &reply, Duration::from_secs(5));
}

fn refuse_without_append(
    stream: &mut std::os::unix::net::UnixStream,
    request: &WireRequest,
) -> bool {
    if service_start::refuse_legacy_append(stream, request) {
        return true;
    }
    if !request.cancel_append {
        return false;
    }
    let _ = transport::write(
        stream,
        &json!({"ok":false,"run":request.run,"code":"graph_append_not_active"}),
        Duration::from_secs(1),
    );
    true
}

fn refused() -> CandidateError {
    CandidateError::new(
        "graph_owner_recovery",
        "Foreground graph owner unavailable or uncertain; explicit recovery is required.",
    )
}
// Only this process's never-admitted attempt may discard its publication without
// guest cleanup. Any graph path (including a symlink) preserves recovery evidence.
fn finish_before_admission(
    publication: &mut Publication,
    candidate: &Candidate,
    run: &str,
    admitted: bool,
) -> Result<bool, CandidateError> {
    if admitted {
        return Ok(false);
    }
    match std::fs::symlink_metadata(super::directory(candidate, run)?) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            publication.finish()?;
            Ok(true)
        }
        Ok(_) => Ok(false),
        Err(_) => Err(refused()),
    }
}
/// Runs startup and retains the relay runtime until authenticated local cleanup or
/// TERM/INT. A ready line is listener/application startup evidence, not daemonization.
/// Caller must keep this foreground process supervised; no detached child is spawned.
pub fn serve(
    candidate: &Candidate,
    options: RunOptions<'_>,
    runtime: HostRelayRuntime,
) -> Result<Receipt, CandidateError> {
    serve_with_environment(
        candidate,
        options,
        runtime,
        &BTreeMap::new(),
        Instant::now() + Duration::from_secs(120),
    )
}
/// Explicit in-memory delivery with an ingress-anchored deadline. Expiry prevents
/// new delivery/exec; it does not revoke environment already held by an application.
pub fn serve_with_environment(
    candidate: &Candidate,
    options: RunOptions<'_>,
    runtime: HostRelayRuntime,
    managed: &BTreeMap<String, BTreeMap<String, String>>,
    deadline: Instant,
) -> Result<Receipt, CandidateError> {
    serve_with_routes(
        candidate,
        options,
        runtime,
        super::ManagedInput {
            values: managed,
            files: &super::ManagedFiles::new(),
        },
        deadline,
        &BTreeMap::new(),
    )
}
/// Reviewed route selectors belong to this foreground owner; publication readiness is
/// additional to application readiness. TLS is provided by a separate authority.
pub fn serve_with_routes(
    candidate: &Candidate,
    options: RunOptions<'_>,
    runtime: HostRelayRuntime,
    managed: super::ManagedInput<'_>,
    deadline: Instant,
    route_slots: &BTreeMap<String, super::RouteSlot>,
) -> Result<Receipt, CandidateError> {
    serve_input(
        candidate,
        options,
        runtime,
        managed,
        deadline,
        route_slots,
        None,
        None,
    )
}

/// Supervise a fresh graph using exact normalized bytes. The owner retains these
/// bytes only in memory. Owner restore is explicitly refused until normalized
/// recovery is implemented; status and owned cleanup remain available.
pub fn serve_normalized_with_routes(
    candidate: &Candidate,
    options: super::NormalizedRunOptions<'_>,
    runtime: HostRelayRuntime,
    managed: super::ManagedInput<'_>,
    deadline: Instant,
    route_slots: &BTreeMap<String, super::RouteSlot>,
) -> Result<Receipt, CandidateError> {
    serve_input(
        candidate,
        options.run,
        runtime,
        managed,
        deadline,
        route_slots,
        Some((options.compose, None)),
        None,
    )
}

/// Same as [`serve_normalized_with_routes`], reusing already-compiled normalized inputs
/// so the foreground owner does not parse and plan the same Compose payload twice.
pub fn serve_normalized_with_routes_compiled(
    candidate: &Candidate,
    options: super::NormalizedRunOptions<'_>,
    compiled: crate::project::inputs::ScopedExecutionInputs,
    runtime: HostRelayRuntime,
    managed: super::ManagedInput<'_>,
    deadline: Instant,
    route_slots: &BTreeMap<String, super::RouteSlot>,
) -> Result<Receipt, CandidateError> {
    serve_input(
        candidate,
        options.run,
        runtime,
        managed,
        deadline,
        route_slots,
        Some((options.compose, None)),
        Some(compiled),
    )
}

/// New foreground ownership after confirmed retirement, retaining the same run/data.
pub fn serve_restore_normalized_with_routes(
    candidate: &Candidate,
    options: super::NormalizedRunOptions<'_>,
    runtime: HostRelayRuntime,
    managed: super::ManagedInput<'_>,
    deadline: Instant,
    route_slots: &BTreeMap<String, super::RouteSlot>,
    generation: &str,
) -> Result<Receipt, CandidateError> {
    serve_input(
        candidate,
        options.run,
        runtime,
        managed,
        deadline,
        route_slots,
        Some((options.compose, Some(generation))),
        None,
    )
}

/// Same as [`serve_restore_normalized_with_routes`], reusing already-compiled normalized
/// inputs so the foreground owner does not parse and plan the same Compose payload twice.
#[allow(clippy::too_many_arguments)]
pub fn serve_restore_normalized_with_routes_compiled(
    candidate: &Candidate,
    options: super::NormalizedRunOptions<'_>,
    compiled: crate::project::inputs::ScopedExecutionInputs,
    runtime: HostRelayRuntime,
    managed: super::ManagedInput<'_>,
    deadline: Instant,
    route_slots: &BTreeMap<String, super::RouteSlot>,
    generation: &str,
) -> Result<Receipt, CandidateError> {
    serve_input(
        candidate,
        options.run,
        runtime,
        managed,
        deadline,
        route_slots,
        Some((options.compose, Some(generation))),
        Some(compiled),
    )
}
/// Read-only selection requires an explicitly retired owner and acknowledged data retention.
pub fn restore_selection(candidate: &Candidate, run: &str) -> Result<Value, CandidateError> {
    let retired = transport::Retired::acquire(candidate, run)?.ok_or_else(refused)?;
    let engine = Engine::connect_cleanup_for_start(candidate)?;
    let (receipt, root) = super::load(candidate, &engine, run)?;
    if receipt.phase != "stopped-data-retained" || receipt.normalized_input.is_none() {
        return Err(refused());
    }
    super::cleanup_enrollment::retention(&root, &receipt)?;
    let resources: Vec<&super::Resource> = receipt.resources.values().collect();
    let check_resources = || -> Result<(), CandidateError> {
        for chunk in resources.chunks(crate::project::execution::MAX_WAVE_CONCURRENCY) {
            let inspected: Vec<Result<Option<Value>, CandidateError>> =
                if chunk.len() == 1 || engine.is_thread_local_fixture() {
                    chunk
                        .iter()
                        .map(|resource| super::inspect_resource(&engine, &receipt, resource))
                        .collect()
                } else {
                    std::thread::scope(|scope| {
                        let handles: Vec<_> = chunk
                            .iter()
                            .map(|resource| {
                                scope.spawn(|| super::inspect_resource(&engine, &receipt, resource))
                            })
                            .collect();
                        handles
                            .into_iter()
                            .map(|handle| handle.join().unwrap_or_else(|_| Err(refused())))
                            .collect()
                    })
                };
            for (resource, outcome) in chunk.iter().zip(inspected) {
                let observed = outcome?;
                if resource.kind == super::Kind::Volume {
                    // A never-created (`reserved`) volume must be absent; settled data present.
                    // A not-yet-selected shared dependency cache may already exist.
                    let retained = super::plan_reconcile::retained_volume(resource);
                    if (retained && observed.is_none())
                        || (!retained && resource.cache.is_none() && observed.is_some())
                    {
                        return Err(refused());
                    }
                } else if resource.phase != "absent" || observed.is_some() {
                    return Err(refused());
                }
            }
        }
        Ok(())
    };
    let compute_generation = || -> Result<String, CandidateError> {
        #[cfg(target_os = "macos")]
        {
            let source_rebind = super::source_device_rebind::select(&engine, &receipt, &root)?;
            super::restore::restore_generation_with_source_rebind(
                &engine,
                &receipt,
                source_rebind.as_ref(),
            )
        }
        #[cfg(not(target_os = "macos"))]
        {
            super::restore::restore_generation(&engine, &receipt)
        }
    };
    // Overlap read-only resource inspection with read-only rebind/volume-generation
    // observation under the same lease, preserving exact resource-first error precedence.
    let (resources_res, generation_res) = if engine.is_thread_local_fixture() {
        let r = check_resources();
        let g = if r.is_ok() {
            compute_generation()
        } else {
            Err(refused())
        };
        (r, g)
    } else {
        std::thread::scope(|scope| {
            let gen_handle = scope.spawn(compute_generation);
            let r = check_resources();
            let g = gen_handle.join().unwrap_or_else(|_| Err(refused()));
            (r, g)
        })
    };
    resources_res?;
    let generation = generation_res?;
    retired.verify()?;
    Ok(
        json!({"run":receipt.run,"owner":receipt.owner,"namespace":receipt.namespace,"plan":receipt.plan_id,
        "generation":generation,"normalized_input":receipt.normalized_input}),
    )
}

#[allow(clippy::too_many_arguments)]
fn serve_input<'a>(
    candidate: &Candidate,
    options: RunOptions<'a>,
    mut runtime: HostRelayRuntime,
    managed: super::ManagedInput<'_>,
    deadline: Instant,
    route_slots: &BTreeMap<String, super::RouteSlot>,
    normalized: Option<(crate::project::NormalizedComposeOptions<'a>, Option<&str>)>,
    precompiled: Option<crate::project::inputs::ScopedExecutionInputs>,
) -> Result<Receipt, CandidateError> {
    let startup = timings::start(Step::GraphOwnerStartup, None);
    if options.routing_enrolled != !route_slots.is_empty() {
        return Err(refused());
    }
    // Keyed, process-local and value-free: only an in-place restart compares it.
    runtime.managed_digest = Some(super::restart_in_place::ManagedDigest::new(managed)?);
    let (managed, files) = (managed.values, managed.files);
    let compiled_normalized = if let Some((compose, _)) = normalized {
        let compiled = match precompiled {
            Some(compiled) => compiled,
            None => super::compile_normalized_inputs(
                candidate,
                &super::NormalizedRunOptions {
                    run: redelivery::options(&options),
                    compose,
                },
                managed,
            )?,
        };
        if !files.is_empty() {
            super::pending_environments(&compiled, files, deadline)?;
        }
        // Authored spec comparison is advisory. Normalized admission already
        // verified the actual input and its binding to the source file.
        runtime.extension_input =
            super::extend::Input::read(compose, &compiled.executable.review.plan).ok();
        Some(compiled)
    } else {
        if !managed.is_empty() || !files.is_empty() {
            // Refuse invalid scoped ownership or payload before publishing an owner.
            // Runtime admission compiles again to detect intervening project changes.
            super::compile_environment_inputs_until(candidate, &options, managed, files, deadline)?;
        }
        None
    };
    let run_id = options.run_id.to_owned();
    let fresh_generation = normalized.and_then(|(_, generation)| generation);
    let mut publication = if fresh_generation.is_some() {
        Publication::bind_retired(candidate, options.run_id)?
    } else {
        Publication::bind(candidate, options.run_id)?
    };
    let signals = match signals::Events::new(&publication) {
        Ok(signals) => signals,
        Err(error) => {
            if fresh_generation.is_some() {
                // This publication is ours; no restore attempt has begun yet.
                publication.finish()?;
            } else {
                finish_before_admission(&mut publication, candidate, &run_id, false)?;
            }
            return Err(error);
        }
    };
    runtime.set_startup_cancellation(Some(signals::startup_pending));
    let stop_request = std::rc::Rc::new(std::cell::RefCell::new(None));
    // Best effort: without it the owner answers only after the start, as before.
    if let (Ok(listener), Ok(root), Ok(owner)) = (
        publication.startup_listener(),
        super::directory(candidate, &run_id),
        super::state::Owner::load(candidate),
    ) {
        runtime.set_startup_requests(Some(Box::new(StartupServer {
            listener,
            root,
            run: run_id.clone(),
            owner: owner.token,
            stop: std::rc::Rc::clone(&stop_request),
            client: None,
            ports: Vec::new(),
        })));
    }
    // Explicit slots reserve as one batch so earlier automatic allocations
    // cannot consume slots requested by services that are still starting.
    let early = route_slots
        .values()
        .all(|slot| *slot == super::RouteSlot::Auto);
    if early {
        runtime.early_publications =
            Some(publishers::EarlyPublications::new(route_slots, deadline));
    }
    let attempt = match (normalized, compiled_normalized) {
        (Some((compose, Some(generation))), Some(compiled)) => {
            super::restore::restore_normalized_foreground_compiled(
                candidate,
                super::NormalizedRunOptions {
                    run: redelivery::options(&options),
                    compose,
                },
                compiled,
                files,
                deadline,
                &mut runtime,
                generation,
                &|| publication.verify(),
            )
        }
        (Some((compose, None)), Some(compiled)) => {
            super::normalized::run_normalized_with_host_dependencies_compiled(
                candidate,
                super::NormalizedRunOptions {
                    run: redelivery::options(&options),
                    compose,
                },
                compiled,
                &mut runtime,
                files,
                deadline,
            )
        }
        _ => super::run_with_host_dependencies_until(
            candidate,
            redelivery::options(&options),
            &mut runtime,
            managed,
            files,
            deadline,
        ),
    };
    runtime.set_startup_cancellation(None);
    runtime.set_startup_requests(None);
    let stop_request = stop_request.borrow_mut().take();
    let mut publishers = runtime
        .early_publications
        .take()
        .map(|early| early.publishers)
        .unwrap_or_default();
    let receipt = match attempt {
        Ok(receipt) => receipt,
        Err(error) => {
            // Read failed services' bounded output before cleanup removes their
            // containers. It travels only in this reply and is never persisted.
            let error = error.with_startup_logs(super::startup_logs::capture(candidate, &run_id));
            if fresh_generation.is_some() && !runtime.admission_started() {
                // Wait out a concurrent read-only holder of the lease: refusing here
                // would exit with this attempt's publication still bound, which
                // blocks every later start of the retained run.
                let engine = Engine::connect_cleanup_wait(candidate)?;
                let (retained, root) = super::load(candidate, &engine, &run_id)?;
                if retained.phase == "stopped-data-retained"
                    && std::fs::symlink_metadata(root.join("state.pending"))
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                {
                    publication.finish()?;
                    return Err(error);
                }
            }
            if finish_before_admission(
                &mut publication,
                candidate,
                &run_id,
                runtime.admission_started(),
            )? {
                reply_stop(stop_request, Err(error.code), &run_id);
                return Err(error);
            }
            let cleaned = publishers
                .cleanup(candidate, &mut runtime, false)
                .and_then(|cleaned| {
                    publishers
                        .reap_after_cleanup(&signals, Instant::now() + Duration::from_secs(5))?;
                    Ok(cleaned)
                });
            // A stop requested during the start is answered as after ready.
            let stopped = stop_request.is_some();
            reply_stop(
                stop_request,
                cleaned.as_ref().map_err(|error| error.code),
                &run_id,
            );
            if let Ok(cleaned) = cleaned {
                publication.finish()?;
                if stopped {
                    return Ok(cleaned);
                }
            }
            return Err(error);
        }
    };
    let mut lifecycle = OwnerLoop::default();
    let mut restore_recovery_error = None;
    let result = (|| {
        if signals.pending() {
            lifecycle.cleanup_attempted = true;
            return publishers.cleanup(candidate, &mut runtime, false);
        }
        if early {
            publishers.finish_early_start(candidate, &receipt, &signals, deadline, route_slots)?;
        } else {
            publishers.start(candidate, &receipt, &signals, deadline, route_slots)?;
        }
        signals.watch_read(runtime.dependency_notification_fd())?;
        let ready =
            json!({"kind":"graph_foreground_ready","run":receipt.run,"phase":receipt.phase});
        // Send on the timing descriptor before flushing readiness. The launcher
        // can drain this completed span even though the graph owner keeps serving.
        if let Some(span) = startup {
            span.finish(Outcome::Ok, false, None, Default::default());
        }
        let mut stdout = std::io::stdout().lock();
        serde_json::to_writer(&mut stdout, &ready).map_err(|_| refused())?;
        writeln!(stdout)
            .and_then(|_| stdout.flush())
            .map_err(|_| refused())?;
        drop(stdout);
        publishers.announce();
        let mut queued = None;
        let mut supervise_restarts = receipt.resources.values().any(|r| {
            r.restart_policy.is_some() && (r.routing.is_some() || !r.loopback_ports.is_empty())
        });
        let mut restart_poll = RestartPollBackoff::new(Instant::now());
        let mut automatic = dependency_refresh::AutomaticRefresh::default();
        let mut watches = dependency_refresh::ListenerWatches::default();
        if watches.sync(&signals, &runtime) {
            automatic.stale(Instant::now());
        }
        loop {
            if queued.is_none() {
                let mut wake = if supervise_restarts {
                    let restart_due = restart_poll.deadline();
                    Some(
                        automatic
                            .deadline()
                            .map_or(restart_due, |due| due.min(restart_due)),
                    )
                } else {
                    automatic.deadline()
                };
                if publishers.has_pending_reap() {
                    let retry = Instant::now() + Duration::from_millis(100);
                    wake = Some(wake.map_or(retry, |due| due.min(retry)));
                }
                match lifecycle.step(signals.wait_until(wake)?) {
                    Action::Cleanup => {
                        return publishers.cleanup(candidate, &mut runtime, false);
                    }
                    Action::ReapPublisher => {
                        // Reap and report, but keep the graph observable and its
                        // authenticated down control available. A dead publisher
                        // is not authority to replace it or replay guest work.
                        publishers.reap_exited(candidate)?;
                        restart_poll.reset(Instant::now());
                    }
                    // A watched refreshable listener exited: a stale notice
                    // without traffic. Its replacement may still be starting.
                    Action::RefreshDependencies => automatic.stale(Instant::now()),
                    Action::Continue => {}
                }
            }
            if publishers.has_pending_reap() {
                publishers.reap_exited(candidate)?;
            }
            if queued.is_none()
                && supervise_restarts
                && restart_poll.is_due(Instant::now())
                && !super::sleep::is_run_sleeping(candidate, &receipt.run)
            {
                publication.verify()?;
                let activity = publishers.supervise_restarts(candidate, &receipt.run, &signals)?;
                restart_poll.record_tick(Instant::now(), activity);
            }
            if queued.is_none() && runtime.drain_dependency_notifications()? {
                // Authenticated traffic reports drift once; there is no idle scan.
                automatic.stale(Instant::now());
            }
            if queued.is_none()
                && !super::sleep::is_run_sleeping(candidate, &receipt.run)
                && automatic.take_due(Instant::now())
            {
                // One attempt at a time. A refusal preserves the graph and leaves
                // changed grants closed; only a pre-effect refusal is retried,
                // after a bounded backoff, and an unconfirmed rebind never is.
                let result =
                    dependency_refresh::automatic(candidate, &mut runtime, &receipt.run, &signals);
                let outcome = dependency_refresh::automatic_outcome(
                    &result,
                    runtime.dependency_rebind_unconfirmed(),
                );
                automatic.finish(outcome, Instant::now());
                if outcome == dependency_refresh::AutomaticOutcome::Refreshed
                    && watches.sync(&signals, &runtime)
                {
                    automatic.stale(Instant::now());
                }
                continue;
            }
            let (mut stream, request) = if let Some(pending) = queued.take() {
                pending
            } else {
                let Some(stream) = publication.accept()? else {
                    continue;
                };
                let request = match transport::read_request(&stream, Duration::from_secs(5)) {
                    Ok(value) => value,
                    Err(_) => continue,
                };
                (stream, request)
            };
            if request.run != receipt.run || !request.exclusive() {
                continue;
            }
            publication.verify()?;
            if refuse_without_append(&mut stream, &request) {
                continue;
            }
            if let Some(extend) = request.extend {
                // An in-place restart adds no route: the frontend keeps its ingress.
                let has_routes = extend.has_routes() && !extend.restarts_in_place();
                let stop = std::rc::Rc::new(std::cell::RefCell::new(None));
                let serve = (|| {
                    Ok::<_, CandidateError>(StartupServer {
                        listener: publication.startup_listener()?,
                        root: super::directory(candidate, &receipt.run)?,
                        run: receipt.run.clone(),
                        owner: receipt.owner.clone(),
                        stop: std::rc::Rc::clone(&stop),
                        client: Some(transport::AppendClientWatch::new(&stream)?),
                        ports: publishers.port_status(),
                    })
                })();
                let response = match serve.and_then(|server| {
                    service_start::handle(
                        candidate,
                        &mut runtime,
                        &mut publishers,
                        &signals,
                        &receipt.run,
                        extend,
                        server,
                    )
                }) {
                    Ok(value) => {
                        // An added route or port may introduce the first restart-supervised service.
                        supervise_restarts = true;
                        restart_poll.reset(Instant::now());
                        if has_routes {
                            // The frontend may have started this graph without
                            // HTTPS. It can now acquire an ingress lease on the
                            // same run. A lost notification never changes ownership.
                            let _ = writeln!(
                                std::io::stdout().lock(),
                                "{}",
                                json!({
                                    "kind":"graph_foreground_routes_added", "run":receipt.run, "phase":"ready-observed"
                                })
                            );
                        }
                        value
                    }
                    Err(error) => service_start::owner_failure(&receipt.run, &error),
                };
                let _ = transport::write(&mut stream, &response, Duration::from_secs(5));
                if let Some(stream) = stop.borrow_mut().take() {
                    queued = Some((
                        stream,
                        WireRequest {
                            cancel_append: false,
                            version: 1,
                            run: receipt.run.clone(),
                            remove_data: Some(false),
                            restore: None,
                            job: None,
                            refresh_dependencies: None,
                            extend: None,
                            timings: None,
                        },
                    ));
                }
                continue;
            }
            if let Some(refresh) = request.refresh_dependencies {
                let response = match dependency_refresh::handle(
                    candidate,
                    &mut runtime,
                    &receipt.run,
                    refresh,
                    &stream,
                    &signals,
                ) {
                    Ok(value) => value,
                    Err(error) => json!({"ok":false,"run":receipt.run,"code":error.code}),
                };
                let _ = transport::write(&mut stream, &response, Duration::from_secs(5));
                if response["ok"] == true && watches.sync(&signals, &runtime) {
                    automatic.stale(Instant::now());
                }
                continue;
            }
            if let Some(job) = request.job {
                if request.restore.is_some() || request.remove_data.is_some() {
                    continue;
                }
                let response =
                    match jobs::handle(candidate, &mut runtime, &receipt.run, job, &stream, || {
                        let Ok(Some(incoming)) = publication.accept() else {
                            return false;
                        };
                        queued = jobs::pending_cleanup(incoming, &receipt.run);
                        queued.is_some()
                    }) {
                        Ok(value) => value,
                        Err(error) => json!({"ok":false,"run":receipt.run,"code":error.code}),
                    };
                let _ = transport::write_job(&mut stream, &response, Duration::from_secs(5));
                continue;
            }
            if let Some(restore) = request.restore {
                if request.remove_data.is_some() {
                    continue;
                }
                let mut effects_started = false;
                let restored = if normalized.is_some() {
                    Err(super::normalized::replay_refused())
                } else {
                    redelivery::restore(
                        candidate,
                        &options,
                        &mut runtime,
                        &restore,
                        &mut effects_started,
                    )
                }
                .and_then(|restored| {
                    publishers
                        .reap_after_cleanup(&signals, Instant::now() + Duration::from_secs(5))?;
                    lifecycle.cleanup_attempted = false;
                    publishers.start(
                        candidate,
                        &restored,
                        &signals,
                        Instant::now() + options.timeout.min(Duration::from_secs(120)),
                        route_slots,
                    )?;
                    Ok(restored)
                });
                let response = match restored {
                    Ok(restored) => {
                        restore_recovery_error = None;
                        restart_poll.reset(Instant::now());
                        json!({"ok":true,"run":restored.run,"phase":restored.phase,"plan":restored.plan_id,"generation":redelivery::generation(&restored)?,"receipt":restored})
                    }
                    Err(error) => {
                        lifecycle.cleanup_attempted |= effects_started;
                        if effects_started {
                            restore_recovery_error = Some(error.code);
                        }
                        let current = super::inspect(candidate, &receipt.run).ok();
                        json!({"ok":false,"run":receipt.run,"code":error.code,"phase":current.as_ref().map(|snapshot| &snapshot.receipt.phase),"recovery_required":effects_started})
                    }
                };
                let _ = transport::write(&mut stream, &response, Duration::from_secs(5));
                continue;
            }
            if let Some(remove_data) = request.remove_data {
                lifecycle.cleanup_attempted = true;
                let capture = request.timings.as_ref().and_then(|ctx| {
                    timings::capture_collector(&ctx.trace, &ctx.parent, timings::Role::Owner)
                });
                let mut run_cleanup = || -> Result<Receipt, (bool, CandidateError)> {
                    let cleaned = publishers
                        .cleanup(candidate, &mut runtime, remove_data)
                        .map_err(|err| (false, err))?;
                    // Explicit, unlike this owner's own cleanup after a failure.
                    if let Ok(root) = super::directory(candidate, &cleaned.run) {
                        super::explicit_cleanup_done(&root);
                    }
                    timings::measure(Step::GraphCleanupReap, None, |_| {
                        publishers
                            .reap_after_cleanup(&signals, Instant::now() + Duration::from_secs(5))
                    })
                    .map_err(|err| (true, err))?;
                    Ok(cleaned)
                };
                let outcome = match &capture {
                    Some((collector, _)) => {
                        timings::observe(Some(collector), Step::GraphCleanup, None, |_| {
                            run_cleanup()
                        })
                    }
                    None => run_cleanup(),
                };
                let timing_lines = capture
                    .as_ref()
                    .map(|(_, sink)| sink.take_lines())
                    .filter(|lines| !lines.is_empty());
                match outcome {
                    Ok(cleaned) => {
                        // A lost reply cannot undo cleanup; completion is also returned to
                        // the foreground caller and retained in the graph journal.
                        let mut reply = json!({"ok":true,"run":cleaned.run,"phase":cleaned.phase,"receipt":cleaned});
                        if let Some(lines) = timing_lines {
                            let mut with_timings = reply.clone();
                            with_timings["timings"] = json!(lines);
                            if serde_json::to_vec(&with_timings)
                                .is_ok_and(|bytes| bytes.len() <= 256 * 1024)
                            {
                                reply = with_timings;
                            }
                        }
                        let _ = transport::write(&mut stream, &reply, Duration::from_secs(5));
                        return Ok(cleaned);
                    }
                    Err((true, error)) => return Err(error),
                    Err((false, error)) => {
                        let mut reply = json!({"ok":false,"run":receipt.run,"code":error.code});
                        if let Some(detail) = error.stop_failures {
                            reply["stop_failures"] = json!(detail);
                        }
                        if let Some(lines) = timing_lines {
                            let mut with_timings = reply.clone();
                            with_timings["timings"] = json!(lines);
                            if serde_json::to_vec(&with_timings)
                                .is_ok_and(|bytes| bytes.len() <= 256 * 1024)
                            {
                                reply = with_timings;
                            }
                        }
                        let _ = transport::write(&mut stream, &reply, Duration::from_secs(5));
                        continue;
                    }
                }
            }
            let status = (|| {
                if let Some(code) = restore_recovery_error {
                    return Ok(
                        json!({"ok":false,"run":receipt.run,"code":code,"foreground_alive":true,"recovery_required":true}),
                    );
                }
                let publisher_error = publishers.observe_readonly(candidate)?;
                if let Some(code) = publisher_error {
                    return Ok(
                        json!({"ok":true,"run":receipt.run,"phase":receipt.phase,"plan":receipt.plan_id,"generation":redelivery::generation(&receipt)?,"foreground_alive":true,"runtime_verified":false,"runtime_error":code,"publisher_ports":publishers.port_status()}),
                    );
                }
                let observer = crate::provider::engine::Observer::connect(candidate)?;
                let root = super::directory(candidate, &receipt.run)?;
                let (loaded_receipt, journal_incomplete, checked) =
                    super::status::stable(&root, || {
                        let verified =
                            super::verify_graph_using(candidate, &observer, &receipt.run)?;
                        let checked =
                            runtime.check_readonly(&observer, &verified.receipt, &verified.root);
                        Ok((verified.receipt, verified.journal_incomplete, checked))
                    })?;
                let images = loaded_receipt
                    .resources
                    .values()
                    .filter_map(|resource| {
                        resource.image.as_ref().map(|image| (&resource.key, image))
                    })
                    .collect::<BTreeMap<_, _>>();
                let runtime_error = if loaded_receipt.extending.is_empty() {
                    checked.err().map(|error| error.code)
                } else {
                    Some("graph_extend_incomplete")
                };
                let dependency_refresh_noop = runtime_error.is_none()
                    && runtime.dependency_refresh_noop(&loaded_receipt, &root);
                Ok::<_, CandidateError>(
                    json!({"ok":true,"run":loaded_receipt.run,"phase":loaded_receipt.phase,"plan":loaded_receipt.plan_id,"generation":redelivery::generation(&loaded_receipt)?,"foreground_alive":true,"journal_incomplete":journal_incomplete,"runtime_verified":runtime_error.is_none(),"runtime_error":runtime_error,"dependency_refresh_noop":dependency_refresh_noop,"publisher_ports":publishers.port_status(),"service_images":images}),
                )
            })();
            let value = match status {
                Ok(value) => value,
                Err(error) => json!({"ok":false,"code":error.code}),
            };
            let _ = transport::write(&mut stream, &value, Duration::from_secs(5));
        }
    })();
    match result {
        Ok(cleaned) => {
            publishers.reap_after_cleanup(&signals, Instant::now() + Duration::from_secs(5))?;
            publication.finish()?;
            Ok(cleaned)
        }
        // A failed explicit cleanup may already have an EffectStarted journal; do
        // not replay it here. Retain publication and graph evidence for recovery.
        Err(error) => {
            publishers.reap_exited(candidate)?;
            if !lifecycle.cleanup_attempted
                && publishers.cleanup(candidate, &mut runtime, false).is_ok()
            {
                publishers.reap_after_cleanup(&signals, Instant::now() + Duration::from_secs(5))?;
                publication.finish()?;
            }
            Err(error)
        }
    }
}
/// Explicit cleanup keeps the live-owner path; only cleanly retired publication
/// under its existing lock permits the independently journaled data-only operation.
pub fn cleanup_request(
    candidate: &Candidate,
    run: &str,
    remove_data: bool,
) -> Result<Value, CandidateError> {
    if remove_data {
        if let Some(removed) = remove_without_live_owner(candidate, run)? {
            return Ok(removed);
        }
    } else if retained_data::lost_removal_selected(candidate, run) {
        // A stopped run's owner retired its publication, so there is no owner to
        // ask. The only retaining effect left is removing containers a lost VM
        // brought back (HACK-2719), under the retirement lock.
        if let Some(guard) = transport::Retired::acquire(candidate, run)? {
            return retained_data::repair_lost_removals(candidate, run, guard);
        }
    }
    request(candidate, run, Some(remove_data))
}

/// Remove data only under the exact guard of a retired or dead owner. Each
/// guard holds the run's operation lock, which a restoring owner must take
/// before it publishes, and removal itself admits only a stopped receipt.
fn remove_without_live_owner(
    candidate: &Candidate,
    run: &str,
) -> Result<Option<Value>, CandidateError> {
    if let Some(guard) = transport::Retired::acquire(candidate, run)? {
        return retained_data::remove(candidate, run, guard).map(Some);
    }
    if let Ok(guard) = transport::DeadOwner::acquire(candidate, run) {
        return retained_data::remove_recovered(candidate, run, guard).map(Some);
    }
    Ok(None)
}

/// Stopped-only data removal (`graph cleanup --remove-data --retained-only`).
/// Unlike [`cleanup_request`] it never falls back to the live-owner request:
/// a live owner, including one restored after the caller confirmed the graph
/// stopped, refuses before any request reaches it, so nothing is stopped.
pub fn remove_retained_data(candidate: &Candidate, run: &str) -> Result<Value, CandidateError> {
    remove_without_live_owner(candidate, run)?.ok_or_else(super::not_retained)
}

/// Status is None; cleanup is Some(remove_data). Missing/stale owners refuse; this
/// never substitutes ordinary graph cleanup or kills an observed PID.
pub fn request(
    candidate: &Candidate,
    run: &str,
    remove_data: Option<bool>,
) -> Result<Value, CandidateError> {
    request_with_append_guard_timeout(candidate, run, remove_data, false, Duration::from_secs(570))
}

/// Bounded read-only owner status query for `graph.status_with_owner`, matching
/// the CLI's 15 s owner-status bound instead of the 570 s cleanup bound.
pub(super) fn request_status_bounded(
    candidate: &Candidate,
    run: &str,
    read_timeout: Duration,
) -> Result<Value, CandidateError> {
    request_with_append_guard_timeout(candidate, run, None, false, read_timeout)
}

/// Hold a retaining stop only while the live owner is appending services.
/// The frontend can then perform its independently fenced data-only removal.
pub fn cancel_append_request(candidate: &Candidate, run: &str) -> Result<Value, CandidateError> {
    request_with_append_guard_timeout(candidate, run, Some(false), true, Duration::from_secs(570))
}

fn request_with_append_guard_timeout(
    candidate: &Candidate,
    run: &str,
    remove_data: Option<bool>,
    cancel_append: bool,
    read_timeout: Duration,
) -> Result<Value, CandidateError> {
    let pin = transport::Pin::load(candidate, run)?;
    // A cleanup diagnostic may name only services in this pinned run's receipt.
    // Retain its identity before the effect and compare again after the reply.
    let selected = remove_data.and_then(|_| admitted_services(candidate, run));
    let timings = if remove_data.is_some() && pin.same_current_executable() {
        timings::current_context()
            .map(|(trace, parent)| transport::TimingsRequest { trace, parent })
    } else {
        None
    };
    let mut stream = pin.connect()?;
    transport::write(
        &mut stream,
        &WireRequest {
            cancel_append,
            version: 1,
            extend: None,
            refresh_dependencies: None,
            run: run.to_owned(),
            remove_data,
            restore: None,
            job: None,
            timings,
        },
        Duration::from_secs(5),
    )?;
    let mut response: Value = transport::read(&mut stream, read_timeout, 256 * 1024)?;
    if let Some(lines) = response
        .as_object_mut()
        .and_then(|map| map.remove("timings"))
        .and_then(|value| serde_json::from_value::<Vec<String>>(value).ok())
    {
        timings::emit_forwarded_lines(&lines);
    }
    let current = response
        .get("stop_failures")
        .and_then(|_| admitted_services(candidate, run));
    let allowed = selected
        .as_ref()
        .filter(|before| current.as_ref() == Some(before));
    validate_owner_response_with_services(response, run, allowed.map(|proof| &proof.services))
}

#[derive(PartialEq, Eq)]
struct AdmittedServices {
    owner: String,
    namespace: String,
    plan: String,
    services: BTreeSet<String>,
    containers: BTreeMap<String, ContainerGeneration>,
}

#[derive(PartialEq, Eq)]
struct ContainerGeneration {
    key: String,
    name: String,
    id: Option<String>,
    image: Option<String>,
}

fn admitted_services(candidate: &Candidate, run: &str) -> Option<AdmittedServices> {
    let root = super::directory(candidate, run).ok()?;
    super::state::check_private_directory(&root).ok()?;
    let selected: Receipt = super::state::read(&root.join("state.json")).ok()?;
    if !super::hex(&selected.owner, 32) {
        return None;
    }
    let (receipt, _) = super::load_at(root, run, &selected.owner).ok()?;
    if !super::hex(&receipt.namespace, 64)
        || !super::hex(&receipt.plan_id, 64)
        || receipt.readiness.len() > super::MAX_SERVICES
        || receipt.readiness.len()
            != receipt
                .resources
                .values()
                .filter(|resource| resource.kind == Kind::Container)
                .count()
        || receipt.readiness.keys().any(|name| {
            !receipt
                .resources
                .get(&format!("container:{name}"))
                .is_some_and(|resource| resource.kind == Kind::Container && resource.key == *name)
        })
    {
        return None;
    }
    // Cleanup may change phases, but diagnostics cannot cross container generations.
    // These private identities are compared locally and never sent in the reply.
    let containers = receipt
        .resources
        .iter()
        .filter(|(_, resource)| resource.kind == Kind::Container)
        .map(|(key, resource)| {
            (
                key.clone(),
                ContainerGeneration {
                    key: resource.key.clone(),
                    name: resource.name.clone(),
                    id: resource.id.clone(),
                    image: resource.image.clone(),
                },
            )
        })
        .collect();
    Some(AdmittedServices {
        owner: receipt.owner,
        namespace: receipt.namespace,
        plan: receipt.plan_id,
        services: receipt.readiness.into_keys().collect(),
        containers,
    })
}

fn validate_owner_response(response: Value, run: &str) -> Result<Value, CandidateError> {
    validate_owner_response_with_services(response, run, None)
}

fn validate_owner_response_with_services(
    response: Value,
    run: &str,
    allowed_services: Option<&BTreeSet<String>>,
) -> Result<Value, CandidateError> {
    if response.get("ok") == Some(&Value::Bool(true)) && response.get("stop_failures").is_some() {
        return Err(refused());
    }
    if response.get("ok") != Some(&Value::Bool(true))
        || response.get("run").and_then(Value::as_str) != Some(run)
    {
        // Older foreground owners omit `run` from a cleanup refusal. The
        // pinned local socket still authenticates this exact owner; expose
        // only its bounded error code, never arbitrary response text.
        let cause = response
            .get("code")
            .and_then(Value::as_str)
            .filter(|code| {
                (1..=64).contains(&code.len())
                    && code.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                    })
            })
            .filter(|_| {
                response.get("ok") == Some(&Value::Bool(false))
                    && response
                        .get("run")
                        .and_then(Value::as_str)
                        .is_none_or(|actual| actual == run)
            });
        let Some(code) = cause else {
            return Err(refused());
        };
        let mut error = refused().with_cause_code(code.to_owned());
        if let Some(raw) = response.get("stop_failures") {
            // The pinned owner may report only an exact-run stop failure. Reject
            // extra or malformed detail rather than forwarding untrusted wire data.
            if response.get("run").and_then(Value::as_str) != Some(run)
                || !matches!(
                    code,
                    "engine_protocol" | "engine_rejected" | "engine_not_found"
                )
            {
                return Err(refused());
            }
            let Ok(detail) = serde_json::from_value::<StopFailuresDiagnostic>(raw.clone()) else {
                return Err(refused());
            };
            if !detail.valid() {
                return Err(refused());
            }
            if !allowed_services.is_some_and(|allowed| {
                detail
                    .failures
                    .iter()
                    .all(|failure| allowed.contains(&failure.service))
            }) {
                return Err(refused());
            }
            error = error.with_stop_failures(detail);
        }
        return Err(error);
    }
    Ok(response)
}

/// Explicit fresh private delivery to the exact live owner. No automatic retry:
/// a lost response requires status inspection and a new execution selection.
pub fn restore_request(
    candidate: &Candidate,
    run: &str,
    plan: &str,
    expected_generation: &str,
    managed: &crate::provider::managed_environment::Managed,
) -> Result<Value, CandidateError> {
    if !super::hex(expected_generation, 64) {
        return Err(refused());
    }
    let bytes = managed.forward(plan, run)?;
    let request = WireRequest {
        cancel_append: false,
        version: 1,
        extend: None,
        refresh_dependencies: None,
        run: run.into(),
        remove_data: None,
        job: None,
        restore: Some(transport::RestoreRequest {
            plan: plan.into(),
            generation: expected_generation.into(),
            environment: transport::PrivateText::from_bytes(&bytes)?,
        }),
        timings: None,
    };
    let pin = transport::Pin::load(candidate, run)?;
    let mut stream = pin.connect()?;
    managed.remaining()?;
    transport::write(&mut stream, &request, Duration::from_secs(5))?;
    let response: Value = transport::read(&mut stream, Duration::from_secs(300), 256 * 1024)?;
    if response.get("ok") == Some(&Value::Bool(false))
        && response.get("run").and_then(Value::as_str) == Some(run)
    {
        return Err(CandidateError::new(
            "graph_foreground_restore_failed",
            if response.get("recovery_required") == Some(&Value::Bool(true)) {
                "Fresh restore did not complete; inspect the retained graph state before explicit recovery. No automatic retry was attempted."
            } else {
                "Fresh restore was refused before cleanup; inspect the current owner, plan, execution generation and fresh input."
            },
        ));
    }
    if response.get("ok") != Some(&Value::Bool(true))
        || response.get("run").and_then(Value::as_str) != Some(run)
        || response.get("plan").and_then(Value::as_str) != Some(plan)
        || !response
            .get("generation")
            .and_then(Value::as_str)
            .is_some_and(|value| super::hex(value, 64))
    {
        return Err(refused());
    }
    Ok(response)
}

const RESTART_POLL_MIN: Duration = Duration::from_secs(1);
const RESTART_POLL_MAX: Duration = Duration::from_secs(15);
const RESTART_POLL_FAST_TICKS: u32 = 2;

/// Adaptive restart supervision schedule for the foreground owner loop.
///
/// Stays at [`RESTART_POLL_MIN`] for the first [`RESTART_POLL_FAST_TICKS`] steady
/// checks after startup or any lifecycle/publisher event so immediate post-start
/// restarts are rebound promptly, then doubles up to [`RESTART_POLL_MAX`] while
/// the graph stays steady so idle graphs do not wake at 1 Hz forever.
struct RestartPollBackoff {
    interval: Duration,
    steady_ticks: u32,
    next_tick: Instant,
}

impl RestartPollBackoff {
    fn new(now: Instant) -> Self {
        Self {
            interval: RESTART_POLL_MIN,
            steady_ticks: 0,
            next_tick: now + RESTART_POLL_MIN,
        }
    }

    fn deadline(&self) -> Instant {
        self.next_tick
    }

    fn is_due(&self, now: Instant) -> bool {
        now >= self.next_tick
    }

    fn reset(&mut self, now: Instant) {
        self.interval = RESTART_POLL_MIN;
        self.steady_ticks = 0;
        self.next_tick = now + RESTART_POLL_MIN;
    }

    fn record_tick(&mut self, now: Instant, activity_observed: bool) {
        if activity_observed {
            self.reset(now);
            return;
        }
        self.steady_ticks = self.steady_ticks.saturating_add(1);
        if self.steady_ticks >= RESTART_POLL_FAST_TICKS {
            self.interval = self.interval.saturating_mul(2).min(RESTART_POLL_MAX);
        }
        self.next_tick = now + self.interval;
    }
}

#[cfg(test)]
mod restart_poll_tests {
    use super::*;

    #[test]
    fn restart_poll_backs_off_when_steady_and_resets_immediately_on_activity() {
        let mut now = Instant::now();
        let mut poll = RestartPollBackoff::new(now);
        assert!(!poll.is_due(now));
        assert_eq!(poll.deadline() - now, Duration::from_secs(1));

        let mut intervals = Vec::new();
        for _ in 0..7 {
            now = poll.deadline();
            assert!(poll.is_due(now));
            poll.record_tick(now, false);
            intervals.push(poll.deadline() - now);
        }
        assert_eq!(
            intervals,
            vec![
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_secs(4),
                Duration::from_secs(8),
                Duration::from_secs(15),
                Duration::from_secs(15),
                Duration::from_secs(15),
            ]
        );

        // Observed restart/publisher activity resets immediately to 1s.
        now = poll.deadline();
        poll.record_tick(now, true);
        assert_eq!(poll.deadline() - now, Duration::from_secs(1));

        // Explicit reset (e.g. publisher exit, extend, restore) also restores 1s.
        now = poll.deadline();
        poll.record_tick(now, false);
        now = poll.deadline();
        poll.record_tick(now, false);
        assert_eq!(poll.deadline() - now, Duration::from_secs(2));
        poll.reset(now);
        assert_eq!(poll.deadline() - now, Duration::from_secs(1));
    }

    #[test]
    fn idle_https_only_restart_resets_backoff_through_probe_recovery_and_rebind() {
        use crate::provider::engine::ConnectionMode;
        use std::net::Ipv4Addr;

        // An HTTPS-only graph has no loopback TCP ports, so port_status() stays
        // empty across both probe recovery and route rebind.
        let run = "a".repeat(32);
        let reservation = "b".repeat(32);
        let mut publishers = publishers::Publishers::default();
        publishers.push_https_child_for_test(&run, &reservation, "web", vec!["web.hack".into()]);
        struct Cleanup<'a>(&'a mut publishers::Publishers);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                self.0.cleanup_test_children();
            }
        }
        let guard = Cleanup(&mut publishers);
        assert!(guard.0.port_status().is_empty());

        let mut now = Instant::now();
        let mut poll = RestartPollBackoff::new(now);

        // Advance steady ticks to the 15s idle cap through production supervise_restarts_with.
        for _ in 0..6 {
            now = poll.deadline();
            let active = guard
                .0
                .supervise_restarts_with(
                    &run,
                    |_| Ok(()),
                    |generations, excluded| {
                        generations
                            .entry("web".to_string())
                            .or_insert_with(|| "gen-1".to_string());
                        super::super::bridges::probe_tick(
                            false,
                            generations,
                            excluded,
                            |_| Ok(()),
                            |_| Ok(BTreeMap::from([("web".into(), "gen-1".into())])),
                            |_, _, _| panic!("steady tick must not rearm"),
                        )
                    },
                    || Ok((Vec::new(), false)),
                    |_, _, _| panic!("steady tick must not rebind"),
                )
                .unwrap();
            assert!(!active);
            assert!(guard.0.port_status().is_empty());
            poll.record_tick(now, active);
        }
        assert_eq!(poll.deadline() - now, RESTART_POLL_MAX);

        // Container restarts to gen-2 while allocation lease is briefly busy:
        // supervise_restarts_with reports deferral activity and resets to 1s.
        now = poll.deadline();
        let deferred_activity = guard
            .0
            .supervise_restarts_with(
                &run,
                |_| Ok(()),
                |generations, excluded| {
                    super::super::bridges::probe_tick(
                        false,
                        generations,
                        excluded,
                        |mode| match mode {
                            ConnectionMode::Cleanup => Ok(()),
                            ConnectionMode::Allocation => {
                                Err(CandidateError::new("provider_busy", "busy"))
                            }
                        },
                        |_| Ok(BTreeMap::from([("web".into(), "gen-2".into())])),
                        |_, _, _| panic!("busy allocation must not rearm"),
                    )
                },
                || Ok((Vec::new(), false)),
                |_, _, _| panic!("deferred tick must not rebind"),
            )
            .unwrap();
        assert!(deferred_activity);
        assert!(guard.0.port_status().is_empty());
        poll.record_tick(now, deferred_activity);
        assert_eq!(poll.deadline() - now, RESTART_POLL_MIN);

        // Next 1s tick rearms the HTTP probe for gen-2: port_status() is still
        // empty, yet probe recovery resets the interval to 1s so the subsequent
        // HTTPS-only rebind runs on the next 1s tick instead of at the 15s cap.
        now = poll.deadline();
        let mut rearmed = Vec::new();
        let probe_activity = guard
            .0
            .supervise_restarts_with(
                &run,
                |_| Ok(()),
                |generations, excluded| {
                    super::super::bridges::probe_tick(
                        false,
                        generations,
                        excluded,
                        |_| Ok(()),
                        |_| Ok(BTreeMap::from([("web".into(), "gen-2".into())])),
                        |_, service, expected| {
                            rearmed.push((service.to_string(), expected.to_string()));
                            Ok(true)
                        },
                    )
                },
                || Ok((Vec::new(), false)),
                |_, _, _| panic!("probe tick has no changed publication yet"),
            )
            .unwrap();
        assert!(probe_activity);
        assert_eq!(rearmed, vec![("web".into(), "gen-2".into())]);
        assert!(guard.0.port_status().is_empty());
        poll.record_tick(now, probe_activity);
        assert_eq!(poll.deadline() - now, RESTART_POLL_MIN);

        // Next 1s tick sees no further probe change, then observes a changed
        // HTTPS-only route assignment (loopback_port: None, so port_status()
        // stays empty): production supervise_restarts_with itself reports
        // activity = true and invokes the rebind path, keeping the poll at 1s.
        now = poll.deadline();
        let https_rebind = super::super::bridges::Rebind {
            slot: 0,
            previous: super::super::bridges::Assignment {
                reservation: reservation.clone(),
                run: run.clone(),
                service: "web".into(),
                generation: "gen-1".into(),
                container_id: "c".repeat(64),
                network_id: "d".repeat(64),
                boot_id: "boot-1".into(),
                phase: "running".into(),
                relay: None,
                loopback_port: None,
            },
            endpoint: super::super::endpoints::GuestEndpoint {
                generation: "gen-2".into(),
                container_id: "c".repeat(64),
                network_id: "d".repeat(64),
                address: Ipv4Addr::new(10, 88, 0, 2),
                port: 3000,
                scope: "guest-network",
                reachability: "guest-bridge",
            },
        };
        let mut rebound_reservations = Vec::new();
        let rebind_activity = guard
            .0
            .supervise_restarts_with(
                &run,
                |_| Ok(()),
                |generations, excluded| {
                    super::super::bridges::probe_tick(
                        false,
                        generations,
                        excluded,
                        |_| Ok(()),
                        |_| Ok(BTreeMap::from([("web".into(), "gen-2".into())])),
                        |_, _, _| panic!("already rearmed"),
                    )
                },
                || Ok((vec![https_rebind.clone()], false)),
                |_, index, selected| {
                    assert_eq!(index, 0);
                    rebound_reservations.push(selected.previous.reservation);
                    Ok(())
                },
            )
            .unwrap();
        assert!(rebind_activity);
        assert_eq!(rebound_reservations, vec![reservation]);
        assert!(guard.0.port_status().is_empty());
        poll.record_tick(now, rebind_activity);
        assert_eq!(poll.deadline() - now, RESTART_POLL_MIN);

        // Steady ticks after rebind return false and resume backoff.
        now = poll.deadline();
        let steady_after = guard
            .0
            .supervise_restarts_with(
                &run,
                |_| Ok(()),
                |generations, excluded| {
                    super::super::bridges::probe_tick(
                        false,
                        generations,
                        excluded,
                        |_| Ok(()),
                        |_| Ok(BTreeMap::from([("web".into(), "gen-2".into())])),
                        |_, _, _| panic!("steady after rebind"),
                    )
                },
                || Ok((Vec::new(), false)),
                |_, _, _| panic!("no rebind when steady"),
            )
            .unwrap();
        assert!(!steady_after);
        poll.record_tick(now, steady_after);
        assert_eq!(poll.deadline() - now, Duration::from_secs(1));
        now = poll.deadline();
        poll.record_tick(now, false);
        assert_eq!(poll.deadline() - now, Duration::from_secs(2));
    }
}
