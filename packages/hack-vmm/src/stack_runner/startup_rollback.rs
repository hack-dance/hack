//! A failed bootstrap discards its VM. Cutting power during a sibling's first
//! database initialization can leave an unusable named volume on every retry.
//! Keep dispatch closed, allow bounded readiness work, then stop the confirmed
//! services on the original boot. Never replace, delete or reset a volume.

use super::{
    AtomicBool, DEFAULT_SHUTDOWN_TIMEOUT, Duration, Instant, Ordering, Session, StackManifest,
    StackServiceSpec, StackServiceState, stop_container_for_down,
};

const MAX_DRAIN: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct Drain {
    until: Option<Instant>,
}

impl Drain {
    /// Called only after dispatch closes. A second failure cannot renew the
    /// grace period, and neither interruption nor expiry grants extra time.
    pub(super) fn limit(&mut self, now: Instant, deadline: Instant) -> Instant {
        *self
            .until
            .get_or_insert_with(|| deadline.min(now + MAX_DRAIN))
    }
}

pub(super) fn initializing(service: &StackServiceSpec) -> bool {
    // Only a generation-bound cancellable guest probe can safely finish
    // without depending on host forwards or another service being started.
    !service.wait_for_exit
        && service.mounts.iter().any(|mount| !mount.readonly)
        && service.health_timing.is_some()
        && service.health_exec_argv.is_some()
        && service.health_http_path.is_none()
}

/// Use the original primary connection, never a new connection via a path
/// that could have been replaced. Iterate the full order backwards so a
/// completed initializer between two services cannot erase their ordering.
/// The startup guard still owns final teardown if these best-effort RPCs fail.
pub(super) fn stop_ready(
    session: &mut Session<'_>,
    manifest: &StackManifest,
    order: &[usize],
    started: &[StackServiceState],
    deadline: Instant,
    interrupted: Option<&AtomicBool>,
) {
    let until = deadline.min(Instant::now() + DEFAULT_SHUTDOWN_TIMEOUT);
    for &idx in order.iter().rev() {
        let service = &manifest.services[idx];
        if !started
            .iter()
            .any(|s| !s.completed_init && s.id == service.id)
        {
            continue;
        }
        let remaining = until.saturating_duration_since(Instant::now());
        let grace_ms = service.stop_grace(remaining);
        if remaining.as_millis() == 0
            || !session.is_idle()
            || interrupted.is_some_and(|f| f.load(Ordering::SeqCst))
        {
            break;
        }
        if let Ok(signal) = service.resolved_stop_signal() {
            session.set_timeout(remaining);
            stop_container_for_down(session, &service.id, signal, grace_ms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_cannot_renew_drain_or_extend_startup() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(300);
        let mut drain = Drain::default();
        let limit = now + Duration::from_secs(10);
        assert_eq!(drain.limit(now, deadline), limit);
        assert_eq!(drain.limit(now + Duration::from_secs(9), deadline), limit);
        assert_eq!(drain.limit(limit, deadline), limit);
        assert_eq!(Drain::default().limit(now, now), now);
        let early = now + Duration::from_millis(500);
        assert_eq!(Drain::default().limit(now, early), early);
    }
}
