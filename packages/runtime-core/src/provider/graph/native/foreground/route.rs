//! The one published route of a native-format run's foreground owner (HACK-2908).
//!
//! The owner reserves a bridge slot, starts the guest relay and launches the
//! same publisher child a Compose-format owner launches, then waits until the
//! host publication is observed. Only then does it report ready. Retirement is
//! part of the run's cleanup (`runtime::cleanup_guarded` releases the
//! publication, the relay and the slot before any container stops); this module
//! only keeps the child, binds an early exit to its journal entry before that
//! cleanup, and reaps it afterwards. It never signals the publisher.
use super::*;
use crate::provider::graph::foreground::publishers::{matches_publication, route_command};
use crate::provider::{graph::bridges, publication};

/// From the ready run to an observed publication: one lease for the
/// reservation, one for the relay, and the child's own lease. It never
/// extends the start's own deadline.
const PUBLISH_BUDGET: Duration = Duration::from_secs(60);
const PUBLISHED_POLL: Duration = Duration::from_millis(10);
/// After cleanup retired the publication, the child exits on its own.
const REAP_BUDGET: Duration = Duration::from_secs(10);

fn unpublished() -> CandidateError {
    error(
        "native_graph_route_unpublished",
        "The native run's route was not published before its deadline, or its publisher exited; the run is being stopped. Values omitted.",
    )
}

/// The owner's exit once the publisher of a ready run's route is gone.
pub(super) fn lost() -> CandidateError {
    error(
        "native_graph_route_lost",
        "The publisher of this native run's route exited; its owner stopped the run with data retained. Values omitted.",
    )
}

/// The owner's direct publisher child and the reservation it serves.
pub(super) struct Published {
    child: std::process::Child,
    owner: String,
    run: String,
    reservation: String,
    exit: Option<publication::ChildExit>,
    /// The child was reaped. Kept apart from `exit`: a reap finds no journal
    /// entry to bind when the publication was already retired.
    settled: bool,
}

/// Reserve, relay and launch the publisher of the receipt's routed service, if
/// it has one, and wait until every hostname is observed for this run and
/// reservation. The child is stored in `kept` as soon as it exists, so the
/// caller's cleanup can reap it after any refusal. A refusal before the child
/// exists leaves at most a reserved slot, which the run's cleanup releases.
pub(super) fn publish(
    candidate: &Candidate,
    receipt: &Receipt,
    start_deadline: Instant,
    check: &dyn Fn() -> Result<(), CandidateError>,
    kept: &mut Option<Published>,
) -> Result<(), CandidateError> {
    let Some((service, route)) = receipt.resources.values().find_map(|resource| {
        resource
            .routing
            .as_ref()
            .map(|route| (resource.key.as_str(), route))
    }) else {
        return Ok(());
    };
    let run = receipt.review.scope().run;
    let deadline = start_deadline.min(Instant::now() + PUBLISH_BUDGET);
    let in_time = || {
        if Instant::now() >= deadline {
            return Err(unpublished());
        }
        check()
    };
    let reserved = bridges::reserve_native_route(candidate, run, service, deadline, check)?;
    let reservation = reserved.assignment.reservation.as_str();
    bridges::start_bridges(
        candidate,
        run,
        &[(reserved.slot, reservation)],
        deadline,
        check,
    )?;
    in_time()?;
    let executable = std::env::current_exe().map_err(|_| refused())?;
    let child = crate::provider::process::spawn_child(&mut route_command(
        &executable,
        &candidate.checkout,
        run,
        reserved.slot,
        reservation,
        &route.hostnames,
    ))
    .map_err(|_| refused())?;
    let published = kept.insert(Published {
        child,
        owner: receipt.owner.clone(),
        run: run.to_owned(),
        reservation: reservation.to_owned(),
        exit: None,
        settled: false,
    });
    loop {
        // The deadline and the publisher are checked before an observation is
        // accepted: ready is never reported late or for a publisher that is gone.
        in_time()?;
        if published.exited()? {
            return Err(unpublished());
        }
        if route.hostnames.iter().all(|hostname| {
            publication::lookup_hostname(candidate, hostname)
                .is_ok_and(|value| matches_publication(&value, hostname, run, reservation))
        }) {
            // The lookup itself takes time; an observation that completes
            // after the deadline is not accepted.
            return in_time();
        }
        std::thread::sleep(PUBLISHED_POLL);
    }
}

impl Published {
    /// Whether the publisher has exited. Observes only; the zombie keeps its
    /// PID until [`Self::before_cleanup`] binds the exit to its journal entry.
    pub(super) fn exited(&self) -> Result<bool, CandidateError> {
        // A reaped child is gone for the kernel; asking about it again would fail.
        if self.settled || self.exit.is_some() {
            return Ok(true);
        }
        publication::child_exit_pending(&self.child)
    }
    /// Before the run's cleanup: record an already-observed exit against the
    /// publication journal, so the cleanup can prove this publisher gone. A
    /// live publisher is left alone; the cleanup stops it through its own
    /// authenticated control channel.
    pub(super) fn before_cleanup(&mut self, candidate: &Candidate) -> Result<(), CandidateError> {
        if self.settled {
            return Ok(());
        }
        if publication::reap_child(
            candidate,
            &self.owner,
            &self.run,
            &self.reservation,
            &mut self.child,
            &mut self.exit,
        )?
        .is_some()
        {
            self.settled = true;
        }
        Ok(())
    }
    /// After the run's cleanup retired the publication: wait for the child.
    /// Never kills it, and never treats its absence as proof of retirement.
    pub(super) fn reap(&mut self) -> Result<(), CandidateError> {
        if self.settled {
            return Ok(());
        }
        let deadline = Instant::now() + REAP_BUDGET;
        loop {
            if self.child.try_wait().map_err(|_| refused())?.is_some() {
                self.settled = true;
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(refused());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
