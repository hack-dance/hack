//! Owned foreground publisher children. Graph journals, never child PIDs, authorize
//! publication retirement. Caller must retain this set across partial failures.
use super::super::owner_loop::PublisherReadiness;
use super::{Candidate, CandidateError, Receipt, signals};
use crate::provider::{graph, publication};
use crate::timings::{self, Attrs, Code, Outcome, Step};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
#[cfg(all(test, feature = "native-stream-relay"))]
mod exit_tests;

fn refused() -> CandidateError {
    CandidateError::new(
        "graph_route_publisher",
        "Owned route publication is incomplete, stale or outside its lifetime; cleanup evidence must be retained.",
    )
}

/// Kill and reap every unreaped direct child launched in this batch before
/// returning an error to graph cleanup: an authorized child might otherwise
/// bind after cleanup observes no socket.
fn stop_and_reap_children(children: &mut [Owned]) -> Result<(), CandidateError> {
    let mut first_error = None;
    for owned in children {
        if owned.exited.is_some() {
            continue;
        }
        let can_wait = match publication::child_exit_pending(&owned.child) {
            Ok(true) => true,
            Ok(false) => {
                if owned.child.kill().is_ok() {
                    true
                } else {
                    if first_error.is_none() {
                        first_error = Some(refused());
                    }
                    false
                }
            }
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
                owned.child.kill().is_ok()
            }
        };
        if !can_wait {
            continue;
        }
        match owned.child.wait() {
            Ok(status) => owned.exited = Some(status),
            Err(_) if first_error.is_none() => first_error = Some(refused()),
            Err(_) => {}
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Poll every launched publication in `items` concurrently until all report
/// ready, rechecking exit state for every child and publication readiness only
/// for items not yet observed ready.
fn await_batch_published<T>(
    items: &[T],
    mut check: impl FnMut() -> Result<(), CandidateError>,
    mut exit_pending: impl FnMut(&T) -> Result<bool, CandidateError>,
    mut is_published: impl FnMut(&T) -> Result<bool, CandidateError>,
    mut sleep: impl FnMut(Instant),
) -> Result<(), CandidateError> {
    let mut pending = (0..items.len()).collect::<Vec<_>>();
    if pending.is_empty() {
        return Ok(());
    }
    let wait_started = Instant::now();
    loop {
        check()?;
        for item in items {
            if exit_pending(item)? {
                return Err(refused());
            }
        }
        let mut waiting = Vec::with_capacity(pending.len());
        for idx in pending {
            if !is_published(&items[idx])? {
                waiting.push(idx);
            }
        }
        if waiting.is_empty() {
            return Ok(());
        }
        pending = waiting;
        sleep(wait_started);
    }
}

struct Owned {
    child: Child,
    run: String,
    reservation: String,
    service: String,
    hostnames: Vec<String>,
    /// Reviewed host port of a loopback TCP publication; `None` for a route.
    port: Option<u16>,
    target: Option<u16>,
    exited: Option<std::process::ExitStatus>,
    exit_proof: Option<publication::ChildExit>,
    /// Exit observed with WNOWAIT; no persisted reaping proof or notice yet.
    exit_pending: bool,
}
impl Owned {
    fn down(&self) -> bool {
        self.exit_pending || self.exited.is_some() || self.exit_proof.is_some()
    }
}

/// What one publisher child serves: a route's hostname set over Unix, or one
/// reviewed loopback TCP port.
enum Frontend<'a> {
    Hostnames(&'a [String]),
    Port(u16),
}

#[derive(Default)]
pub(in crate::provider::graph) struct Publishers {
    children: Vec<Owned>,
    probe_generations: BTreeMap<String, String>,
    owner: String,
    announce: bool,
}

pub(in crate::provider::graph) struct EarlyPublications {
    pub(super) publishers: Publishers,
    slots: BTreeMap<String, graph::RouteSlot>,
    deadline: Instant,
    deferred: BTreeMap<String, String>,
    pub(super) rolled_back: bool,
    pub(super) resumed: BTreeSet<String>,
}

impl EarlyPublications {
    pub(super) fn new(slots: &BTreeMap<String, graph::RouteSlot>, deadline: Instant) -> Self {
        Self {
            publishers: Publishers::default(),
            slots: slots.clone(),
            deadline,
            deferred: BTreeMap::new(),
            rolled_back: false,
            resumed: BTreeSet::new(),
        }
    }

    pub(in crate::provider::graph) fn publish(
        &mut self,
        engine: &graph::Engine<'_>,
        receipt: &Receipt,
        service: &str,
        container_id: &str,
        cancel: impl Fn() -> Result<(), CandidateError>,
    ) -> Result<(), CandidateError> {
        let resource = receipt
            .resources
            .get(&format!("container:{service}"))
            .ok_or_else(refused)?;
        if resource.routing.is_none() && resource.loopback_ports.is_empty() {
            return Ok(());
        }
        if resource.routing.is_some() != self.slots.contains_key(service) {
            return Err(refused());
        }
        timings::measure_candidate(Step::ContainerPublish, None, |_| {
            let candidate = engine.guest().candidate();
            let run = &receipt.run;
            let check = || {
                cancel()?;
                if signals::startup_pending() || Instant::now() >= self.deadline {
                    Err(refused())
                } else {
                    Ok(())
                }
            };
            check()?;
            self.publishers.owner.clone_from(&receipt.owner);
            let relay_span = timings::start(Step::GraphPublishRelays, None);
            let selected = match graph::bridges::admit_ready_service(
                engine,
                run,
                service,
                container_id,
                self.slots.get(service).copied(),
            ) {
                Ok(selected) => {
                    if let Some(span) = relay_span {
                        span.finish(Outcome::Ok, false, None, Attrs::default());
                    }
                    selected
                }
                Err(error) if error.code == "bridge_endpoint_pending" => {
                    if let Some(span) = relay_span {
                        span.finish(
                            Outcome::Skipped,
                            false,
                            Code::from_error(&error),
                            Attrs::default(),
                        );
                    }
                    self.deferred
                        .insert(service.to_owned(), container_id.to_owned());
                    return Ok(());
                }
                Err(error) => {
                    if let Some(span) = relay_span {
                        span.finish(
                            Outcome::Error,
                            false,
                            Code::from_error(&error),
                            Attrs::default(),
                        );
                    }
                    return Err(error);
                }
            };
            let first = self.publishers.children.len();
            let mut probe_generations = Vec::new();
            for (slot, assignment) in selected {
                let port = assignment.loopback_port.map(|binding| binding.host_port);
                let hostnames = if port.is_none() {
                    match resource.routing.as_ref() {
                        Some(routing) => routing.hostnames.clone(),
                        None => {
                            stop_and_reap_children(&mut self.publishers.children[first..])?;
                            return Err(refused());
                        }
                    }
                } else {
                    Vec::new()
                };
                // Revalidate the host bridge store, live container target/boot_id, and
                // upstream socket path right before authorizing the publisher child,
                // without repeating the guest `relay::operate("inspect")` exec that
                // `admit_ready_service` just proved under the same exclusive lease.
                let upstream = || {
                    graph::bridges::publication_upstream_admitted(
                        engine,
                        run,
                        slot,
                        &assignment.reservation,
                        port,
                        &hostnames,
                        Some((service, container_id)),
                    )
                };
                let endpoint = match graph::bridges::prepare_publication_upstream(
                    engine,
                    resource,
                    slot,
                    &assignment,
                    port,
                    &hostnames,
                ) {
                    Ok(endpoint) => endpoint,
                    Err(error) => {
                        stop_and_reap_children(&mut self.publishers.children[first..])?;
                        return Err(error);
                    }
                };
                let child = match publication::launch_child(
                    candidate,
                    &publication::Launch {
                        owner: &receipt.owner,
                        run,
                        reservation: &assignment.reservation,
                        slot,
                        port,
                        hostnames: &hostnames,
                        upstream: &endpoint,
                    },
                    || {
                        check()?;
                        if upstream()? != endpoint {
                            return Err(refused());
                        }
                        check()
                    },
                ) {
                    Ok(child) => child,
                    Err(error) => {
                        stop_and_reap_children(&mut self.publishers.children[first..])?;
                        return Err(error);
                    }
                };
                if port.is_none() && resource.restart_policy.is_some() {
                    probe_generations.push(assignment.generation);
                }
                self.publishers.children.push(Owned {
                    child,
                    run: run.clone(),
                    reservation: assignment.reservation,
                    service: service.to_owned(),
                    hostnames,
                    port,
                    target: assignment.loopback_port.map(|binding| binding.target),
                    exited: None,
                    exit_proof: None,
                    exit_pending: false,
                });
            }
            if first < self.publishers.children.len() {
                let observed = timings::measure_candidate(Step::GraphPublishAwait, None, |_| {
                    let launched = &self.publishers.children[first..];
                    await_batch_published(
                        launched,
                        check,
                        |owned| publication::child_exit_pending(&owned.child),
                        |owned| {
                            if published(candidate, owned).is_err() {
                                return Ok(false);
                            }
                            #[cfg(debug_assertions)]
                            graph::publisher_recovery_fault(candidate, run, "publisher-bound")?;
                            Ok(true)
                        },
                        |wait_started| std::thread::sleep(published_poll_delay(wait_started)),
                    )
                });
                if let Err(error) = observed {
                    stop_and_reap_children(&mut self.publishers.children[first..])?;
                    return Err(error);
                }
            }
            for generation in probe_generations {
                self.publishers
                    .probe_generations
                    .insert(service.to_owned(), generation);
            }
            Ok(())
        })
    }

    pub(in crate::provider::graph) fn settle(
        &mut self,
        engine: &graph::Engine<'_>,
        receipt: &Receipt,
        stop: impl Fn() -> Result<(), CandidateError>,
    ) -> Result<(), CandidateError> {
        while !self.deferred.is_empty() {
            for (service, id) in std::mem::take(&mut self.deferred) {
                stop()?;
                self.publish(engine, receipt, &service, &id, &stop)?;
            }
            if !self.deferred.is_empty() {
                std::thread::sleep(
                    PENDING_ENDPOINT_POLL
                        .min(self.deadline.saturating_duration_since(Instant::now())),
                );
            }
        }
        Ok(())
    }

    pub(in crate::provider::graph) fn verify_extension(
        &mut self,
        candidate: &Candidate,
        receipt: &Receipt,
    ) -> Result<(), CandidateError> {
        self.publishers
            .verify_count(receipt, Some(&receipt.extending))?;
        self.publishers.verify_live(candidate)
    }

    pub(in crate::provider::graph) fn mark_rolled_back(&mut self) {
        self.rolled_back = true;
    }

    pub(in crate::provider::graph) fn resume(
        &mut self,
        receipt: &Receipt,
        services: &BTreeSet<String>,
    ) {
        for service in services {
            if receipt.resources[&format!("container:{service}")]
                .routing
                .is_some()
            {
                self.slots.insert(service.clone(), graph::RouteSlot::Auto);
            }
        }
        self.resumed.clone_from(services);
    }
}

fn command(
    executable: &Path,
    checkout: &Path,
    run: &str,
    slot: u8,
    reservation: &str,
    frontend: Frontend<'_>,
) -> Command {
    arguments(
        crate::provider::process::publisher_command(executable),
        checkout,
        run,
        slot,
        reservation,
        frontend,
    )
}

/// The publisher's environment, streams and arguments on a prepared command.
fn arguments(
    mut command: Command,
    checkout: &Path,
    run: &str,
    slot: u8,
    reservation: &str,
    frontend: Frontend<'_>,
) -> Command {
    command
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .arg("--candidate-root")
        .arg(checkout)
        .args(["graph", "publish-bridge", "--run-id", run, "--slot"])
        .arg(slot.to_string())
        .args(["--expect-reservation", reservation]);
    match frontend {
        Frontend::Hostnames(hostnames) => {
            command.arg("--unix");
            for hostname in hostnames {
                command.args(["--hostname", hostname]);
            }
        }
        Frontend::Port(port) => {
            command.arg("--port").arg(port.to_string());
        }
    }
    command
}

/// The same publisher command for a native-format run's owner (HACK-2908),
/// started in a session of its own: see
/// [`crate::provider::process::session_publisher_command`].
#[cfg(feature = "native-config-plan")]
pub(in crate::provider::graph) fn route_command(
    executable: &Path,
    checkout: &Path,
    run: &str,
    slot: u8,
    reservation: &str,
    hostnames: &[String],
) -> Command {
    arguments(
        crate::provider::process::session_publisher_command(executable),
        checkout,
        run,
        slot,
        reservation,
        Frontend::Hostnames(hostnames),
    )
}

impl Publishers {
    pub(super) fn reap_resumed(
        &mut self,
        services: &BTreeSet<String>,
        signals: &signals::Events,
    ) -> Result<(), CandidateError> {
        let deadline = Instant::now() + Duration::from_secs(5);
        for index in (0..self.children.len()).rev() {
            if services.contains(&self.children[index].service) {
                self.reap_one_after_cleanup(index, signals, deadline)?;
            }
        }
        self.probe_generations
            .retain(|name, _| !services.contains(name));
        Ok(())
    }

    pub(super) fn absorb(
        &mut self,
        other: Self,
        signals: &signals::Events,
    ) -> Result<(), CandidateError> {
        let first = self.children.len();
        self.children.extend(other.children);
        self.probe_generations.extend(other.probe_generations);
        for owned in &self.children[first..] {
            signals.watch_child(&owned.child)?;
        }
        Ok(())
    }

    pub(super) fn finish_early_start(
        &mut self,
        candidate: &Candidate,
        receipt: &Receipt,
        signals: &signals::Events,
        deadline: Instant,
        slots: &BTreeMap<String, graph::RouteSlot>,
    ) -> Result<(), CandidateError> {
        self.verify_count(receipt, None)?;
        if self.children.is_empty() && slots.is_empty() {
            return Ok(());
        }
        for owned in &self.children {
            signals.watch_child(&owned.child)?;
        }
        graph::bridges::supervise_probes(
            candidate,
            &receipt.run,
            &mut self.probe_generations,
            Some(deadline),
            &BTreeSet::new(),
            &|| check_deadline(signals, deadline),
        )?;
        self.verify_live(candidate)
    }

    fn verify_count(
        &self,
        receipt: &Receipt,
        services: Option<&BTreeSet<String>>,
    ) -> Result<(), CandidateError> {
        let count: usize = receipt
            .resources
            .values()
            .filter(|resource| services.is_none_or(|set| set.contains(&resource.key)))
            .map(|resource| resource.loopback_ports.len() + usize::from(resource.routing.is_some()))
            .sum();
        if count != self.children.len() {
            return Err(refused());
        }
        Ok(())
    }

    /// Notices may follow only the successfully flushed foreground readiness frame.
    pub(super) fn announce(&mut self) {
        self.announce = true;
    }

    pub(super) fn cleanup(
        &mut self,
        candidate: &Candidate,
        runtime: &mut graph::HostRelayRuntime,
        remove_data: bool,
    ) -> Result<Receipt, CandidateError> {
        self.reap_exited_with(candidate, true, |run, port| {
            exit_notice(&mut std::io::stdout().lock(), run, port)
        })?;
        runtime.cleanup(candidate, remove_data)
    }
    /// The caller must hold no Engine/provider lease. The provider reserves the
    /// complete reviewed route set atomically against pool-wide bridge capacity.
    /// On error, call enrolled graph cleanup and then reap this same set.
    pub(super) fn start(
        &mut self,
        candidate: &Candidate,
        receipt: &Receipt,
        signals: &signals::Events,
        deadline: Instant,
        slots: &BTreeMap<String, graph::RouteSlot>,
    ) -> Result<(), CandidateError> {
        if !self.children.is_empty() || receipt.phase != "ready-observed" {
            return Err(refused());
        }
        self.owner.clone_from(&receipt.owner);
        let routes = receipt
            .resources
            .values()
            .filter_map(|resource| {
                resource
                    .routing
                    .as_ref()
                    .map(|route| (&resource.key, route))
            })
            .collect::<BTreeMap<_, _>>();
        let explicit = slots
            .values()
            .filter_map(|choice| match choice {
                graph::RouteSlot::Explicit(slot) => Some(*slot),
                graph::RouteSlot::Auto => None,
            })
            .collect::<Vec<_>>();
        if routes.len() > 32
            || routes
                .keys()
                .map(|name| name.as_str())
                .collect::<BTreeSet<_>>()
                != slots.keys().map(String::as_str).collect::<BTreeSet<_>>()
            || explicit.iter().any(|slot| *slot >= 32)
            || explicit.iter().collect::<BTreeSet<_>>().len() != explicit.len()
            || routes
                .values()
                .any(|route| !graph::routes::valid_intent(route))
        {
            return Err(refused());
        }
        let loopback = receipt
            .resources
            .values()
            .flat_map(|resource| resource.loopback_ports.iter())
            .count();
        if loopback > graph::config::MAX_LOOPBACK_PORTS {
            return Err(refused());
        }
        if routes.is_empty() && loopback == 0 {
            return Ok(());
        }
        let executable = std::env::current_exe().map_err(|_| refused())?;
        self.probe_generations.clear();
        // Only restart-supervised routes can seed a probe generation. Reserving
        // publications below still independently checks every selected endpoint.
        if receipt
            .resources
            .values()
            .any(|resource| resource.routing.is_some() && resource.restart_policy.is_some())
        {
            timings::measure(Step::GraphPublishSeed, None, |_| {
                graph::bridges::supervise_probes(
                    candidate,
                    &receipt.run,
                    &mut self.probe_generations,
                    Some(deadline),
                    &BTreeSet::new(),
                    &|| check_deadline(signals, deadline),
                )
            })?;
        }
        check_deadline(signals, deadline)?;
        // One snapshot and one registry update reserve every route and port.
        // `started` readiness can finish while an image healthcheck is still
        // starting; wait for those endpoints within the same startup deadline.
        let reserved = timings::measure(Step::GraphPublishReserve, None, |_| {
            retry_pending_endpoint(
                || {
                    super::super::bridges::reserve_publications(
                        candidate,
                        receipt,
                        slots,
                        deadline,
                        &|| check_deadline(signals, deadline),
                    )
                },
                || {
                    std::thread::sleep(PENDING_ENDPOINT_POLL);
                    check_deadline(signals, deadline)
                },
            )
        })?;
        let mut launches = Vec::new();
        for (service, route) in &routes {
            let selected = reserved.routes.get(*service).ok_or_else(refused)?;
            launches.push((selected, Frontend::Hostnames(&route.hostnames)));
        }
        for (port, selected) in &reserved.ports {
            launches.push((selected, Frontend::Port(*port)));
        }
        if launches.len() != reserved.routes.len() + reserved.ports.len()
            || reserved.ports.len() != loopback
        {
            return Err(refused());
        }
        check_deadline(signals, deadline)?;
        // One provider lease starts every relay. A refusal leaves the reserved and
        // started slots to the caller's enrolled cleanup, as one refused start did.
        let batch = launches
            .iter()
            .map(|(selected, _)| (selected.slot, selected.assignment.reservation.as_str()))
            .collect::<Vec<_>>();
        timings::measure(Step::GraphPublishRelays, None, |_| {
            super::super::bridges::start_bridges(candidate, &receipt.run, &batch, deadline, &|| {
                check_deadline(signals, deadline)
            })
        })?;
        // Every child is owned (and watched) as soon as it exists; they take the
        // provider lease in turn while this owner observes all of them together.
        let first = self.children.len();
        for (selected, frontend) in launches {
            check_deadline(signals, deadline)?;
            let assignment = &selected.assignment;
            let (hostnames, port) = match &frontend {
                Frontend::Hostnames(names) => (names.to_vec(), None),
                Frontend::Port(port) => (Vec::new(), Some(*port)),
            };
            let child = crate::provider::process::spawn_child(&mut command(
                &executable,
                &candidate.checkout,
                &receipt.run,
                selected.slot,
                &assignment.reservation,
                frontend,
            ))
            .map_err(|_| refused())?;
            self.children.push(Owned {
                child,
                run: receipt.run.clone(),
                reservation: assignment.reservation.clone(),
                service: assignment.service.clone(),
                hostnames,
                port,
                target: assignment.loopback_port.map(|binding| binding.target),
                exited: None,
                exit_proof: None,
                exit_pending: false,
            });
            signals.watch_child(&self.children.last().expect("pushed").child)?;
        }
        timings::measure(Step::GraphPublishAwait, None, |_| {
            self.await_published(
                candidate,
                signals,
                deadline,
                first,
                PublisherReadiness::Startup,
            )?;
            self.verify_live(candidate)
        })
    }

    /// Waits until every child from `first` on observes its publication. Only
    /// children not yet observed are read again, every 10 ms.
    fn await_published(
        &mut self,
        candidate: &Candidate,
        signals: &signals::Events,
        deadline: Instant,
        first: usize,
        scope: PublisherReadiness,
    ) -> Result<(), CandidateError> {
        let mut pending = (first..self.children.len()).collect::<Vec<_>>();
        if pending.is_empty() {
            return Err(refused());
        }
        let wait_started = Instant::now();
        loop {
            check_deadline(signals, deadline)?;
            let mut waiting = Vec::with_capacity(pending.len());
            for selected in pending {
                if !self.publication_ready_with(candidate, selected, scope, published)? {
                    waiting.push(selected);
                }
            }
            if waiting.is_empty() {
                return Ok(());
            }
            pending = waiting;
            std::thread::sleep(published_poll_delay(wait_started));
        }
    }

    /// The publication observer is fixed to `published` in production. Tests
    /// replace only that read boundary, retaining real native child reaping.
    fn publication_ready_with(
        &mut self,
        candidate: &Candidate,
        selected: usize,
        scope: PublisherReadiness,
        observe: impl FnOnce(&Candidate, &Owned) -> Result<(), CandidateError>,
    ) -> Result<bool, CandidateError> {
        let any_down = self.reap_exited(candidate)?;
        let owned = self.children.get(selected).ok_or_else(refused)?;
        if scope.blocked_by_exit(owned.down(), any_down) {
            return Err(refused());
        }
        Ok(observe(candidate, owned).is_ok())
    }

    fn replacement_port_busy(&self, selected: usize) -> Result<bool, CandidateError> {
        let owned = self.children.get(selected).ok_or_else(refused)?;
        Ok(owned.exited.is_some()
            && owned.port.is_some_and(|port| {
                publication::require_loopback_port_free(port)
                    .is_err_and(|error| error.code == "published_port_in_use")
            }))
    }

    /// Point-in-time publisher ownership, not guest health or TLS request proof.
    pub(super) fn verify_live(&mut self, candidate: &Candidate) -> Result<(), CandidateError> {
        if !self.observe_live(candidate)? {
            return Err(refused());
        }
        Ok(())
    }
    /// Status sees an exit without consuming the waitable child or committing
    /// its exit proof. The owner's child-event path retains responsibility for reaping.
    pub(super) fn observe_readonly(
        &self,
        candidate: &Candidate,
    ) -> Result<Option<&'static str>, CandidateError> {
        for owned in &self.children {
            if owned.exited.is_some() || owned.exit_proof.is_some() {
                return Ok(Some("publisher_exited"));
            }
            if owned.exit_pending || publication::child_exit_pending(&owned.child)? {
                return Ok(Some("publisher_exit_pending"));
            }
            published(candidate, owned)?;
        }
        Ok(None)
    }

    pub(super) fn observe_live(&mut self, candidate: &Candidate) -> Result<bool, CandidateError> {
        let exited = self.reap_exited(candidate)?;
        for owned in &mut self.children {
            if !owned.down() {
                published(candidate, owned)?;
            }
        }
        Ok(!exited)
    }
    pub(super) fn reap_exited(&mut self, candidate: &Candidate) -> Result<bool, CandidateError> {
        self.reap_exited_with_notice(candidate, |run, port| {
            exit_notice(&mut std::io::stdout().lock(), run, port)
        })
    }

    fn reap_exited_with_notice(
        &mut self,
        candidate: &Candidate,
        notice: impl FnMut(&str, Option<u16>) -> std::io::Result<()>,
    ) -> Result<bool, CandidateError> {
        self.reap_exited_with(candidate, false, notice)
    }

    fn reap_exited_with(
        &mut self,
        candidate: &Candidate,
        wait: bool,
        mut notice: impl FnMut(&str, Option<u16>) -> std::io::Result<()>,
    ) -> Result<bool, CandidateError> {
        let mut exited = false;
        for owned in &mut self.children {
            if owned.exited.is_none() {
                if owned.exit_proof.is_none() {
                    owned.exit_pending |= publication::child_exit_pending(&owned.child)?;
                }
                let reap = if wait {
                    publication::reap_child
                } else {
                    publication::try_reap_child
                };
                owned.exited = match reap(
                    candidate,
                    &self.owner,
                    &owned.run,
                    &owned.reservation,
                    &mut owned.child,
                    &mut owned.exit_proof,
                ) {
                    Err(error) if !wait && error.code == "provider_busy" => None,
                    outcome => outcome?,
                };
                if owned.exited.is_some() {
                    owned.exit_pending = false;
                }
                if self.announce && owned.exited.is_some() {
                    // A dead frontend can close stdout before its publisher is
                    // reaped. Presentation must not prevent retaining cleanup;
                    // identity and journal errors above still refuse normally.
                    let _ = notice(&owned.run, owned.port);
                }
            }
            exited |= owned.down();
        }
        Ok(exited)
    }

    pub(super) fn has_pending_reap(&self) -> bool {
        self.children.iter().any(|owned| owned.exit_pending)
    }

    /// Presentation only; each entry belongs to this owner's retained child.
    pub(super) fn port_status(&self) -> Vec<serde_json::Value> {
        self.children
            .iter()
            .filter_map(|owned| {
                owned.port.map(|port| {
            serde_json::json!({"service":owned.service,"port":port,"target":owned.target,"state":if owned.down() {"down"} else {"observed"}})
        })
            })
            .collect()
    }

    /// The foreground owner alone follows engine restart generations. Fully
    /// retire and reap one old reservation before reserving its replacement;
    /// neighboring publishers remain enrolled and watched throughout.
    /// Returns `true` when any restart, probe recovery, HTTPS/port rebind,
    /// publisher exit, or lease deferral occurred so the caller resets its
    /// adaptive poll interval to 1 s.
    pub(super) fn supervise_restarts(
        &mut self,
        candidate: &Candidate,
        run: &str,
        signals: &signals::Events,
    ) -> Result<bool, CandidateError> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let check = || check_deadline(signals, deadline);
        self.supervise_restarts_with(
            run,
            |publishers| publishers.reap_exited(candidate).map(|_| ()),
            |probe_generations, excluded| {
                graph::bridges::supervise_probes(
                    candidate,
                    run,
                    probe_generations,
                    None,
                    excluded,
                    &check,
                )
            },
            || graph::bridges::changed_publications(candidate, run),
            |publishers, index, selected| {
                check_deadline(signals, deadline)?;
                if !graph::bridges::retire_rebind(candidate, &selected, &check)? {
                    return Ok(());
                }
                publishers.reap_one_after_cleanup(index, signals, deadline)?;
                let assignment = match graph::bridges::reserve_rebind(candidate, &selected, &check)
                {
                    Err(error) if error.code == "published_port_in_use" => {
                        eprintln!("Published port busy; publication remains retired.");
                        return Ok(());
                    }
                    outcome => outcome?,
                };
                check_deadline(signals, deadline)?;
                graph::start_bridge(candidate, run, selected.slot, &assignment.reservation)?;
                check_deadline(signals, deadline)?;
                let executable = std::env::current_exe().map_err(|_| refused())?;
                let frontend = publishers.frontend_for(candidate, run, &assignment)?;
                let reservation = assignment.reservation.clone();
                let child = crate::provider::process::spawn_child(&mut command(
                    &executable,
                    &candidate.checkout,
                    run,
                    selected.slot,
                    &assignment.reservation,
                    match frontend.0 {
                        Some(port) => Frontend::Port(port),
                        None => Frontend::Hostnames(&frontend.1),
                    },
                ))
                .map_err(|_| refused())?;
                let replacement = publishers.children.len();
                publishers.children.push(Owned {
                    child,
                    run: run.into(),
                    reservation: assignment.reservation,
                    service: assignment.service,
                    port: frontend.0,
                    target: assignment.loopback_port.map(|binding| binding.target),
                    hostnames: frontend.1,
                    exited: None,
                    exit_proof: None,
                    exit_pending: false,
                });
                signals.watch_child(&publishers.children[replacement].child)?;
                if let Err(error) = publishers.await_published(
                    candidate,
                    signals,
                    deadline,
                    replacement,
                    PublisherReadiness::Replacement,
                ) {
                    // The listener can be taken after reservation. Never reuse this
                    // launch intent: fully retire it and retain unrelated children.
                    publishers.reap_exited(candidate)?;
                    let busy = publishers.replacement_port_busy(replacement)?;
                    if !busy {
                        return Err(error);
                    }
                    graph::release_bridge(candidate, run, selected.slot, &reservation)?;
                    publishers.reap_one_after_cleanup(
                        replacement,
                        signals,
                        Instant::now() + Duration::from_secs(5),
                    )?;
                    eprintln!("Published port busy; publication remains retired.");
                }
                Ok(())
            },
        )
    }

    pub(super) fn supervise_restarts_with(
        &mut self,
        run: &str,
        mut reap_exited: impl FnMut(&mut Self) -> Result<(), CandidateError>,
        mut supervise_probes: impl FnMut(
            &mut BTreeMap<String, String>,
            &BTreeSet<String>,
        ) -> Result<bool, CandidateError>,
        mut changed_publications: impl FnMut() -> Result<
            (Vec<graph::bridges::Rebind>, bool),
            CandidateError,
        >,
        mut apply_rebind: impl FnMut(
            &mut Self,
            usize,
            graph::bridges::Rebind,
        ) -> Result<(), CandidateError>,
    ) -> Result<bool, CandidateError> {
        let down_before = self.children.iter().filter(|child| child.down()).count();
        reap_exited(self)?;
        let mut activity = self.has_pending_reap()
            || self.children.iter().filter(|child| child.down()).count() != down_before;
        let excluded: BTreeSet<String> = self
            .children
            .iter()
            .filter(|child| child.down())
            .map(|child| child.service.clone())
            .collect();
        activity |= supervise_probes(&mut self.probe_generations, &excluded)?;
        let (changed, deferred) = changed_publications()?;
        activity |= deferred;
        for selected in changed {
            let index = self
                .children
                .iter()
                .position(|child| {
                    child.run == run && child.reservation == selected.previous.reservation
                })
                .ok_or_else(refused)?;
            // A service generation does not grant resurrection of its exited
            // host publisher. Other owned publishers keep following restarts.
            if self.children[index].down()
                || !graph::bridges::supervised_service(&excluded, &selected.previous.service)
            {
                continue;
            }
            activity = true;
            apply_rebind(self, index, selected)?;
        }
        activity |= self.has_pending_reap();
        Ok(activity)
    }

    #[cfg(test)]
    pub(super) fn push_https_child_for_test(
        &mut self,
        run: &str,
        reservation: &str,
        service: &str,
        hostnames: Vec<String>,
    ) {
        let child = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn dummy publisher child");
        self.children.push(Owned {
            child,
            run: run.to_owned(),
            reservation: reservation.to_owned(),
            service: service.to_owned(),
            hostnames,
            port: None,
            target: None,
            exited: None,
            exit_proof: None,
            exit_pending: false,
        });
    }

    #[cfg(test)]
    pub(super) fn cleanup_test_children(&mut self) {
        for owned in &mut self.children {
            let _ = owned.child.kill();
            let _ = owned.child.wait();
        }
        self.children.clear();
    }

    fn frontend_for(
        &self,
        candidate: &Candidate,
        run: &str,
        assignment: &graph::bridges::Assignment,
    ) -> Result<(Option<u16>, Vec<String>), CandidateError> {
        if let Some(port) = assignment.loopback_port {
            return Ok((Some(port.host_port), Vec::new()));
        }
        let snapshot = graph::inspect(candidate, run)?;
        let route = snapshot
            .receipt
            .resources
            .get(&format!("container:{}", assignment.service))
            .and_then(|r| r.routing.as_ref())
            .ok_or_else(refused)?;
        Ok((None, route.hostnames.clone()))
    }

    /// Exact single-child counterpart of whole-graph reaping. No kill, PID-based
    /// retirement or handle loss on timeout; the bridge journal authorizes this.
    fn reap_one_after_cleanup(
        &mut self,
        index: usize,
        signals: &signals::Events,
        deadline: Instant,
    ) -> Result<(), CandidateError> {
        signals.unwatch_child(&self.children.get(index).ok_or_else(refused)?.child)?;
        let started = Instant::now();
        loop {
            if self
                .children
                .get_mut(index)
                .ok_or_else(refused)?
                .child
                .try_wait()
                .map_err(|_| refused())?
                .is_some()
            {
                self.children.remove(index);
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(refused());
            }
            std::thread::sleep(published_poll_delay(started));
        }
    }

    /// Call only after graph-owned cleanup. Never kills a publisher or substitutes
    /// process absence for publication/bridge retirement. Timeout retains handles.
    pub(super) fn reap_after_cleanup(
        &mut self,
        signals: &signals::Events,
        deadline: Instant,
    ) -> Result<(), CandidateError> {
        // cleanup() must persist each already-observed exit before guest effects.
        // Never let try_wait below consume an uncommitted pending proof.
        if self.has_pending_reap() {
            return Err(refused());
        }
        for owned in &self.children {
            signals.unwatch_child(&owned.child)?;
        }
        let started = Instant::now();
        loop {
            let mut all = true;
            for owned in &mut self.children {
                all &= owned.child.try_wait().map_err(|_| refused())?.is_some();
            }
            if all {
                self.children.clear();
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(refused());
            }
            std::thread::sleep(published_poll_delay(started));
        }
    }
}

fn exit_notice(
    output: &mut impl std::io::Write,
    run: &str,
    port: Option<u16>,
) -> std::io::Result<()> {
    let notice = serde_json::json!({"kind":"graph_publisher_exit","run":run,"port":port});
    serde_json::to_writer(&mut *output, &notice).map_err(|error| {
        std::io::Error::new(
            error.io_error_kind().unwrap_or(std::io::ErrorKind::Other),
            error,
        )
    })?;
    writeln!(output).and_then(|_| output.flush())
}

const PENDING_ENDPOINT_POLL: Duration = Duration::from_millis(100);
const PUBLISHED_POLL: Duration = Duration::from_millis(10);
const PUBLISHED_FAST_POLL: Duration = Duration::from_millis(2);
const PUBLISHED_FAST_WINDOW: Duration = Duration::from_millis(50);

fn published_poll_delay(started: Instant) -> Duration {
    if started.elapsed() < PUBLISHED_FAST_WINDOW {
        PUBLISHED_FAST_POLL
    } else {
        PUBLISHED_POLL
    }
}

/// Repeats `attempt` only while it refuses with `bridge_endpoint_pending`; each
/// refusal wrote nothing. `wait` bounds the loop: its error ends it unchanged.
/// Every other outcome, success or refusal, returns at once.
fn retry_pending_endpoint<T>(
    mut attempt: impl FnMut() -> Result<T, CandidateError>,
    mut wait: impl FnMut() -> Result<(), CandidateError>,
) -> Result<T, CandidateError> {
    loop {
        match attempt() {
            Err(refusal) if refusal.code == "bridge_endpoint_pending" => wait()?,
            outcome => return outcome,
        }
    }
}

fn check_deadline(signals: &signals::Events, deadline: Instant) -> Result<(), CandidateError> {
    if signals.pending() || Instant::now() >= deadline {
        Err(refused())
    } else {
        Ok(())
    }
}

fn published(candidate: &Candidate, owned: &Owned) -> Result<(), CandidateError> {
    if let Some(port) = owned.port {
        let value = publication::lookup_port(candidate, &owned.run, &owned.reservation, port)?;
        return if value["state"] == "publication-observed" && value["port"] == port {
            Ok(())
        } else {
            Err(refused())
        };
    }
    for hostname in &owned.hostnames {
        let value = publication::lookup_hostname(candidate, hostname)?;
        if !matches_publication(&value, hostname, &owned.run, &owned.reservation) {
            return Err(refused());
        }
    }
    Ok(())
}

pub(in crate::provider::graph) fn matches_publication(
    value: &serde_json::Value,
    hostname: &str,
    run: &str,
    reservation: &str,
) -> bool {
    value["hostname"] == hostname
        && value["run"] == run
        && value["reservation"] == reservation
        && value["state"] == "publication-observed"
}

#[cfg(test)]
mod tests {
    #[test]
    fn status_distinguishes_waitable_and_reaped_publishers_without_reaping() {
        let fixture = graph::tests::Fixture::new();
        let candidate = Candidate::discover(&fixture.0).unwrap();
        let child = Command::new("sh").args(["-c", "exit 7"]).spawn().unwrap();
        let mut publishers = Publishers::default();
        publishers.children.push(Owned {
            child,
            run: "a".repeat(32),
            reservation: "b".repeat(32),
            service: "web".into(),
            hostnames: Vec::new(),
            port: None,
            target: None,
            exited: None,
            exit_proof: None,
            exit_pending: false,
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !publication::child_exit_pending(&publishers.children[0].child).unwrap() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let _lease =
            crate::provider::state::Lock::acquire(&candidate.state_root.join("run/smolvm"))
                .unwrap();
        assert_eq!(
            publishers.observe_readonly(&candidate).unwrap(),
            Some("publisher_exit_pending")
        );
        assert!(publication::child_exit_pending(&publishers.children[0].child).unwrap());
        let status = publishers.children[0].child.wait().unwrap();
        publishers.children[0].exited = Some(status);
        assert_eq!(
            publishers.observe_readonly(&candidate).unwrap(),
            Some("publisher_exited")
        );
    }

    use super::*;
    #[test]
    fn publication_must_match_every_owned_identity_field() {
        let value = serde_json::json!({"hostname":"one.example","run":"run","reservation":"reservation","state":"publication-observed"});
        assert!(matches_publication(
            &value,
            "one.example",
            "run",
            "reservation"
        ));
        for key in ["hostname", "run", "reservation", "state"] {
            let mut changed = value.clone();
            changed[key] = serde_json::json!("different");
            assert!(!matches_publication(
                &changed,
                "one.example",
                "run",
                "reservation"
            ));
        }
    }

    #[test]
    fn child_argv_has_exact_public_scope_and_no_environment_overlay() {
        let command = command(
            Path::new("/candidate"),
            Path::new("/checkout"),
            "run",
            3,
            "reservation",
            Frontend::Hostnames(&["one.example".into(), "two.example".into()]),
        );
        let args = command
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            args,
            [
                "--candidate-root",
                "/checkout",
                "graph",
                "publish-bridge",
                "--run-id",
                "run",
                "--slot",
                "3",
                "--expect-reservation",
                "reservation",
                "--unix",
                "--hostname",
                "one.example",
                "--hostname",
                "two.example"
            ]
        );
        assert_eq!(command.get_program(), "/candidate");
        assert_eq!(command.get_envs().count(), 0);
    }

    #[test]
    fn loopback_child_argv_names_only_its_reviewed_port() {
        let command = command(
            Path::new("/candidate"),
            Path::new("/checkout"),
            "run",
            4,
            "reservation",
            Frontend::Port(8787),
        );
        let args = command
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            args,
            [
                "--candidate-root",
                "/checkout",
                "graph",
                "publish-bridge",
                "--run-id",
                "run",
                "--slot",
                "4",
                "--expect-reservation",
                "reservation",
                "--port",
                "8787"
            ]
        );
        assert_eq!(command.get_envs().count(), 0);
    }

    #[test]
    fn pending_endpoint_waits_within_the_bound_but_other_refusals_do_not() {
        let pending = || CandidateError::new("bridge_endpoint_pending", "pending");
        let mut attempts = 0;
        let mut waits = 0;
        let reserved = retry_pending_endpoint(
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(pending())
                } else {
                    Ok(attempts)
                }
            },
            || {
                waits += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!((reserved, waits), (3, 2));

        let mut waits = 0;
        let expired = retry_pending_endpoint(
            || Err::<(), _>(pending()),
            || {
                waits += 1;
                if waits < 2 { Ok(()) } else { Err(refused()) }
            },
        )
        .unwrap_err();
        assert_eq!((expired.code, waits), ("graph_route_publisher", 2));

        let mut attempts = 0;
        let unavailable = retry_pending_endpoint(
            || {
                attempts += 1;
                Err::<(), _>(CandidateError::new("bridge_endpoint_unavailable", "gone"))
            },
            || panic!("a permanent refusal must not wait"),
        )
        .unwrap_err();
        assert_eq!(
            (unavailable.code, attempts),
            ("bridge_endpoint_unavailable", 1)
        );
    }

    #[test]
    fn await_batch_published_overlaps_readiness_and_skips_rechecking_ready_items() {
        use std::cell::Cell;

        let items = [0usize, 1];
        let round = Cell::new(0usize);
        let mut sleeps = 0usize;
        let mut published_checks = [0usize; 2];
        await_batch_published(
            &items,
            || {
                round.set(round.get() + 1);
                Ok(())
            },
            |_| Ok(false),
            |&idx| {
                published_checks[idx] += 1;
                let current = round.get();
                Ok((idx == 0 && current >= 2) || (idx == 1 && current >= 3))
            },
            |_| sleeps += 1,
        )
        .unwrap();
        assert_eq!(round.get(), 3);
        assert_eq!(sleeps, 2);
        assert_eq!(published_checks, [2, 3]);
    }

    #[test]
    fn await_batch_published_catches_exit_of_already_ready_sibling() {
        use std::cell::Cell;

        let items = [0usize, 1];
        let round = Cell::new(0usize);
        let err = await_batch_published(
            &items,
            || {
                round.set(round.get() + 1);
                Ok(())
            },
            |&idx| Ok(idx == 0 && round.get() >= 2),
            |&idx| Ok(idx == 0),
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err.code, "graph_route_publisher");
        assert_eq!(round.get(), 2);
    }
}
