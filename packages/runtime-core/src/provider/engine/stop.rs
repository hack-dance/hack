//! Cleanup-only stop effects. Workers share transport, never the VM mutation lease.
use super::*;
use crate::error::StopFailureStage;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Instant,
};

// Native recovery fixtures may route one immutable stop target to an owned
// test socket. This never exists in a production build or changes the guest
// transport, validation, worker joins, or retry policy.
#[cfg(all(
    test,
    target_os = "macos",
    target_arch = "aarch64",
    feature = "environment-launcher"
))]
mod test_socket {
    use super::*;
    use std::{
        cell::RefCell,
        path::Path,
        sync::{
            Arc, OnceLock,
            atomic::{AtomicUsize, Ordering},
        },
    };

    struct Selection {
        id: Arc<OnceLock<String>>,
        client: Client,
        attempts: Arc<AtomicUsize>,
    }
    thread_local! {
        static SELECTED: RefCell<Option<Selection>> = const { RefCell::new(None) };
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            SELECTED.with(|selected| *selected.borrow_mut() = None);
        }
    }
    pub(in crate::provider) fn with_socket<T>(
        id: Arc<OnceLock<String>>,
        socket: &Path,
        attempts: Arc<AtomicUsize>,
        action: impl FnOnce() -> T,
    ) -> Result<T, CandidateError> {
        let client = Transport::new(socket, Duration::from_secs(10))?.client;
        SELECTED.with(|selected| {
            assert!(selected.borrow().is_none(), "nested test stop transport");
            *selected.borrow_mut() = Some(Selection {
                id,
                client,
                attempts,
            });
        });
        let _reset = Reset;
        Ok(action())
    }
    pub(super) fn for_id(id: &str) -> Option<Client> {
        SELECTED.with(|selected| {
            let selected = selected.borrow();
            let selected = selected
                .as_ref()
                .filter(|value| value.id.get().is_some_and(|target| target == id))?;
            selected.attempts.fetch_add(1, Ordering::SeqCst);
            Some(selected.client.clone())
        })
    }
}

#[cfg(all(
    test,
    target_os = "macos",
    target_arch = "aarch64",
    feature = "environment-launcher"
))]
pub(in crate::provider) use test_socket::with_socket as with_test_stop_socket;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::provider) struct StopTiming {
    /// True when the engine actually executed the stop (HTTP 204); false when
    /// the container was already stopped (HTTP 304).
    pub(in crate::provider) stopped_by_request: bool,
    /// Wall-clock duration of the successful stop HTTP request in milliseconds.
    pub(in crate::provider) wait_ms: u64,
}

pub(in crate::provider) struct StopFailure {
    pub id: String,
    pub stage: StopFailureStage,
}

pub(in crate::provider) struct StopBatchFailure {
    pub error: CandidateError,
    /// Boxed slice, not `Vec`, to keep `Result<_, StopBatchFailure>` small.
    pub failures: Box<[StopFailure]>,
}

impl StopBatchFailure {
    fn plain(error: CandidateError) -> Self {
        Self {
            error,
            failures: Box::default(),
        }
    }
}

fn validate(stops: &[(String, u64)]) -> Result<(), CandidateError> {
    let mut ids = BTreeSet::new();
    if stops.len() > super::super::environment::MAX_MANAGED_SERVICES
        || stops.iter().any(|(id, grace)| {
            id.len() != 64
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                || *grace > 30
                || !ids.insert(id)
        })
    {
        return Err(failure(
            "Container stop requires distinct immutable IDs and bounded grace.",
        ));
    }
    Ok(())
}

impl Engine<'_> {
    /// The caller has inspected ownership under this engine's retained mutation lease.
    /// This grants stop only, including on cleanup connections without allocation admission.
    /// All workers are joined before returning, even after a partial failure.
    // Only macOS one-off and interrupted-start recovery use the plain wrapper.
    // Graph shutdown uses the diagnosed batch on every supported host.
    #[cfg(target_os = "macos")]
    pub(in crate::provider) fn stop_containers(
        &self,
        stops: &[(String, u64)],
    ) -> Result<(), CandidateError> {
        self.stop_containers_diagnosed(stops)
            .map_err(|failure| failure.error)
    }

    /// Disarm an owned container's engine restart policy before a stop. This is
    /// a reducing effect like stop: it never allocates or starts anything, so it
    /// is permitted on cleanup connections. The caller has inspected ownership and
    /// must reinspect afterward; a transport success is not proof of the change.
    pub(in crate::provider) fn disarm_restart_policy(
        &self,
        id: &str,
    ) -> Result<(), CandidateError> {
        if id.len() != 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(failure(
                "Restart policy update requires an immutable container ID.",
            ));
        }
        self.guest.verify()?;
        let body = serde_json::json!({"RestartPolicy":{"Name":"no","MaximumRetryCount":0}});
        let path = format!("/v1.53/containers/{id}/update");
        #[cfg(test)]
        if fixture::active(self.guest.candidate()) {
            let result = fixture::request(self.guest.candidate(), Method::POST, &path, Some(&body));
            self.guest.verify()?;
            return result.map(|_| ());
        }
        let result = self.transport.request(Method::POST, &path, Some(&body));
        self.guest.verify()?;
        result.map(|_| ())
    }

    #[cfg(any(target_os = "macos", all(test, feature = "environment-launcher")))]
    pub(in crate::provider) fn stop_containers_diagnosed(
        &self,
        stops: &[(String, u64)],
    ) -> Result<(), StopBatchFailure> {
        self.stop_containers_timed(stops).map(|_| ())
    }

    pub(in crate::provider) fn stop_containers_timed(
        &self,
        stops: &[(String, u64)],
    ) -> Result<BTreeMap<String, StopTiming>, StopBatchFailure> {
        validate(stops).map_err(StopBatchFailure::plain)?;
        self.guest.verify().map_err(StopBatchFailure::plain)?;
        #[cfg(test)]
        if fixture::active(self.guest.candidate()) {
            let mut timings = BTreeMap::new();
            for (id, grace) in stops {
                let started = Instant::now();
                let path = format!("/v1.53/containers/{id}/stop?t={grace}");
                if let Err(error) =
                    fixture::request(self.guest.candidate(), Method::POST, &path, None)
                {
                    if error.code != "engine_not_found" {
                        return Err(StopBatchFailure {
                            error,
                            failures: vec![StopFailure {
                                id: id.clone(),
                                stage: StopFailureStage::Response,
                            }]
                            .into_boxed_slice(),
                        });
                    }
                } else {
                    timings.insert(
                        id.clone(),
                        StopTiming {
                            stopped_by_request: true,
                            wait_ms: u64::try_from(started.elapsed().as_millis())
                                .unwrap_or(u64::MAX),
                        },
                    );
                }
            }
            self.guest.verify().map_err(StopBatchFailure::plain)?;
            return Ok(timings);
        }
        let result = crate::timings::measure(crate::timings::Step::ContainerStop, None, |_| {
            batch(
                &self.transport.client,
                stops,
                Instant::now() + stop_budget(stops),
            )
        });
        self.guest.verify().map_err(StopBatchFailure::plain)?;
        result
    }
}

/// The guest engine may serialize stop requests even when the host dispatches
/// them together. Account for their declared grace, capped below the foreground
/// cleanup request timeout. Exceeding the bound leaves effects uncertain.
fn stop_budget(stops: &[(String, u64)]) -> Duration {
    let seconds = stops.iter().fold(30_u64, |total, (_, grace)| {
        total.saturating_add((*grace).max(1))
    });
    Duration::from_secs(seconds.clamp(40, 540))
}

/// Stop requests in flight per batch. Each stop holds one engine connection for
/// up to its grace period. Dispatching all 14 stops of a qualification graph at
/// once failed at the connect stage while the provider host process held most of
/// its descriptor limit in lingering engine connections (HACK-1302).
/// [`stop_budget`] already covers fully serialized grace periods, so bounded
/// dispatch still fits the budget when every stop takes its full grace.
const STOP_CONCURRENCY: usize = 4;
/// A connect that failed or timed out sent no request bytes, so another attempt
/// is not a replay. Retries stay inside the batch deadline and inside this window
/// from a stop's first connect failure, which covers observed descriptor drain.
const CONNECT_RETRY_WINDOW: Duration = Duration::from_secs(30);
const CONNECT_BACKOFF_START: Duration = Duration::from_millis(25);
const CONNECT_BACKOFF_MAX: Duration = Duration::from_millis(500);
/// A connect retry starts only with at least this long left (HACK-2368). A retry with a
/// few milliseconds left is cut by the request timeout, which cannot say whether the
/// connection was made, so it would turn a clean "the engine never answered" into an
/// uncertain timeout.
const CONNECT_RETRY_MIN_BUDGET: Duration = Duration::from_millis(250);

#[derive(Clone, Copy)]
struct Policy {
    concurrency: usize,
    connect_window: Duration,
    backoff_start: Duration,
    backoff_max: Duration,
    /// The least time left for a connect retry to start; see [`CONNECT_RETRY_MIN_BUDGET`].
    retry_min_budget: Duration,
    /// Waits between connect attempts. Tests substitute a scheduler that
    /// oversleeps, as a loaded host does.
    pause: fn(Duration),
    /// The clock `attempt` reads; tests substitute a virtual one so the retry bounds
    /// are checked without depending on the host's scheduling.
    now: fn() -> Instant,
}

const POLICY: Policy = Policy {
    concurrency: STOP_CONCURRENCY,
    connect_window: CONNECT_RETRY_WINDOW,
    backoff_start: CONNECT_BACKOFF_START,
    backoff_max: CONNECT_BACKOFF_MAX,
    retry_min_budget: CONNECT_RETRY_MIN_BUDGET,
    pause: std::thread::sleep,
    now: Instant::now,
};

type Attempt<T = ()> = Result<T, (CandidateError, StopFailureStage)>;

fn batch(
    client: &Client,
    stops: &[(String, u64)],
    deadline: Instant,
) -> Result<BTreeMap<String, StopTiming>, StopBatchFailure> {
    validate(stops).map_err(StopBatchFailure::plain)?;
    // Test transport selection is thread-local to the caller, so resolve every
    // target before any worker starts.
    let targets = stops
        .iter()
        .map(|(id, grace)| {
            let client = client.clone();
            #[cfg(all(
                test,
                target_os = "macos",
                target_arch = "aarch64",
                feature = "environment-launcher"
            ))]
            let client = test_socket::for_id(id).unwrap_or(client);
            (
                client,
                format!("http://hack-local/v1.53/containers/{id}/stop?t={grace}"),
            )
        })
        .collect::<Vec<_>>();
    dispatch_with(stops, deadline, POLICY, |index, remaining| {
        let (client, path) = &targets[index];
        send(client, path, remaining)
    })
}

/// One HTTP stop. A non-connect failure is never retried: the request may have
/// reached the engine, and only later ownership-checked inspection decides.
fn send(client: &Client, path: &str, remaining: Duration) -> Attempt<StopTiming> {
    let started = Instant::now();
    let response = client.post(path).timeout(remaining).send().map_err(|error| {
        let stage = if error.is_connect() && error.is_timeout() {
            StopFailureStage::ConnectTimeout
        } else if error.is_connect() {
            StopFailureStage::Connect
        } else if error.is_timeout() {
            StopFailureStage::Timeout
        } else {
            StopFailureStage::Transport
        };
        (
            failure(
                "Container stop failed or timed out; no stop was replayed and no forced deletion was authorized.",
            ),
            stage,
        )
    })?;
    let wait_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    // A natural exit can race the preceding running observation. Only
    // subsequent ownership-checked inspection establishes terminal state.
    if response.status().as_u16() == 304 {
        return Ok(StopTiming {
            stopped_by_request: false,
            wait_ms,
        });
    }
    response_bytes(response)
        .map(|_| StopTiming {
            stopped_by_request: true,
            wait_ms,
        })
        .map_err(|error| (error, StopFailureStage::Response))
}

#[cfg(test)]
fn dispatch<S>(
    stops: &[(String, u64)],
    deadline: Instant,
    policy: Policy,
    send: S,
) -> Result<(), StopBatchFailure>
where
    S: Fn(usize, Duration) -> Attempt<()> + Sync,
{
    dispatch_with(stops, deadline, policy, send).map(|_| ())
}

/// Runs every stop through at most `policy.concurrency` workers that share one
/// queue, then joins them all, even after failures. Every stop gets exactly one
/// recorded outcome: a stop whose worker panicked, or that no worker could take,
/// is reported with the `worker` stage, because its effect is unknown.
fn dispatch_with<T, S>(
    stops: &[(String, u64)],
    deadline: Instant,
    policy: Policy,
    send: S,
) -> Result<BTreeMap<String, T>, StopBatchFailure>
where
    T: Send,
    S: Fn(usize, Duration) -> Attempt<T> + Sync,
{
    let next = AtomicUsize::new(0);
    let unreachable = AtomicBool::new(false);
    let outcomes = stops.iter().map(|_| Mutex::new(None)).collect::<Vec<_>>();
    std::thread::scope(|scope| {
        let workers = (0..policy.concurrency.clamp(1, stops.len().max(1)))
            .map_while(|_| {
                std::thread::Builder::new()
                    .name("hack-container-stop".into())
                    .spawn_scoped(scope, || {
                        loop {
                            let index = next.fetch_add(1, Ordering::SeqCst);
                            let Some(slot) = outcomes.get(index) else {
                                break;
                            };
                            let outcome = attempt(index, deadline, policy, &unreachable, &send);
                            *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
                        }
                    })
                    .ok()
            })
            .collect::<Vec<_>>();
        // A panicked worker leaves its current stop unrecorded; its siblings
        // keep draining the queue.
        for worker in workers {
            let _ = worker.join();
        }
    });
    let mut first_error = None;
    let mut failures = Vec::new();
    let mut succeeded = BTreeMap::new();
    for ((id, _), slot) in stops.iter().zip(outcomes) {
        let outcome = slot.into_inner().unwrap_or_else(PoisonError::into_inner);
        let (error, stage) = match outcome {
            Some(Ok(value)) => {
                succeeded.insert(id.clone(), value);
                continue;
            }
            Some(Err(failed)) => failed,
            None => (
                failure(
                    "Container stop worker failed or did not start; effects require inspection.",
                ),
                StopFailureStage::Worker,
            ),
        };
        first_error.get_or_insert(error);
        failures.push(StopFailure {
            id: id.clone(),
            stage,
        });
    }
    match first_error {
        Some(error) => Err(StopBatchFailure {
            error,
            failures: failures.into(),
        }),
        None => Ok(succeeded),
    }
}

/// Sends one stop, retrying only connect-stage failures with capped backoff.
/// Once any stop exhausts its connect window, the engine is treated as
/// unreachable for this batch and later connect failures return at once.
/// When the deadline passes during a backoff, the stop keeps its last connect
/// stage: no attempt sent request bytes, so its effect is known, not uncertain.
fn attempt<T, S>(
    index: usize,
    deadline: Instant,
    policy: Policy,
    unreachable: &AtomicBool,
    send: &S,
) -> Attempt<T>
where
    S: Fn(usize, Duration) -> Attempt<T>,
{
    let mut window = None;
    let mut backoff = policy.backoff_start;
    let mut last_connect = None;
    loop {
        let Some(remaining) = deadline
            .checked_duration_since((policy.now)())
            .filter(|remaining| !remaining.is_zero())
        else {
            return Err(last_connect.unwrap_or_else(|| {
                (
                    failure("Container stop batch deadline expired; effects may be uncertain."),
                    StopFailureStage::Deadline,
                )
            }));
        };
        // Only connect failures so far, and too little time for another attempt to finish:
        // the stop never reached the engine, so report the last connect failure rather than
        // start a request whose timeout could not say so. A pause that overslept on a
        // loaded host lands here.
        if remaining < policy.retry_min_budget {
            if let Some(last) = last_connect.take() {
                return Err(last);
            }
        }
        match send(index, remaining) {
            Err((error, stage))
                if matches!(
                    stage,
                    StopFailureStage::Connect | StopFailureStage::ConnectTimeout
                ) =>
            {
                let now = (policy.now)();
                let until = (*window.get_or_insert(now + policy.connect_window)).min(deadline);
                if unreachable.load(Ordering::SeqCst)
                    || now + backoff + policy.retry_min_budget > until
                {
                    unreachable.store(true, Ordering::SeqCst);
                    return Err((error, stage));
                }
                last_connect = Some((error, stage));
                (policy.pause)(backoff);
                backoff = backoff.saturating_mul(2).min(policy.backoff_max);
            }
            outcome => return outcome,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, os::unix::net::UnixListener};

    #[test]
    fn stops_reject_unbounded_aliased_or_mutable_targets_before_transport() {
        assert!(validate(&[("name".into(), 10)]).is_err());
        assert!(validate(&[("a".repeat(64), 31)]).is_err());
        assert!(validate(&[("a".repeat(64), 1), ("a".repeat(64), 2)]).is_err());
        assert!(
            validate(
                &(0..33)
                    .map(|n| (format!("{n:064x}"), 0))
                    .collect::<Vec<_>>()
            )
            .is_err()
        );
        assert!(validate(&[("a".repeat(64), 0), ("b".repeat(64), 30)]).is_ok());
    }

    #[test]
    fn stop_budget_covers_guest_serialization_without_exceeding_request_bound() {
        let stops = (0..14)
            .map(|n| (format!("{n:064x}"), 10))
            .collect::<Vec<_>>();
        assert_eq!(stop_budget(&stops), Duration::from_secs(170));
        let largest = (0..32)
            .map(|n| (format!("{n:064x}"), 30))
            .collect::<Vec<_>>();
        assert_eq!(stop_budget(&largest), Duration::from_secs(540));
    }

    fn ids(count: usize) -> Vec<(String, u64)> {
        (0..count).map(|n| (format!("{n:064x}"), 1)).collect()
    }

    fn socket_path(label: &str) -> std::path::PathBuf {
        crate::socket_test_parent().join(format!(
            "hs-{label}-{}-{}.sock",
            std::process::id(),
            crate::node::now()
        ))
    }

    /// Reads one request head and returns the stop target index from its path.
    fn read_stop(socket: &mut std::os::unix::net::UnixStream) -> usize {
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            socket.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
            assert!(request.len() <= 8192);
        }
        let line = std::str::from_utf8(&request)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_owned();
        let target = line
            .strip_prefix("POST /v1.53/containers/")
            .and_then(|rest| rest.strip_suffix("/stop?t=1 HTTP/1.1"))
            .unwrap_or_else(|| panic!("unexpected stop request {line}"));
        usize::from_str_radix(target, 16).unwrap()
    }

    fn reply(socket: &mut std::os::unix::net::UnixStream, status: &str, body: &str) {
        socket
            .write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
    }

    fn quick(window: Duration) -> Policy {
        Policy {
            concurrency: STOP_CONCURRENCY,
            connect_window: window,
            backoff_start: Duration::from_millis(1),
            backoff_max: Duration::from_millis(4),
            retry_min_budget: Duration::ZERO,
            pause: std::thread::sleep,
            now: Instant::now,
        }
    }

    fn connect_failure(stage: StopFailureStage) -> Attempt {
        Err((failure("value-free connect failure"), stage))
    }

    #[test]
    fn socket_batch_bounds_in_flight_stops_and_joins_every_worker_without_response_retry() {
        for fail in [false, true] {
            let path = socket_path(&format!("bound-{fail}"));
            let listener = UnixListener::bind(&path).unwrap();
            listener.set_nonblocking(true).unwrap();
            let server = std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(20);
                let mut seen = BTreeSet::new();
                let mut held = Vec::new();
                let mut peak = 0;
                let mut last_accept = Instant::now();
                while seen.len() < 32 || !held.is_empty() {
                    assert!(Instant::now() < deadline, "stop batch stalled");
                    match listener.accept() {
                        Ok((mut socket, _)) => {
                            let index = read_stop(&mut socket);
                            assert!(seen.insert(index), "stop {index} was replayed");
                            held.push((index, socket));
                            peak = peak.max(held.len());
                            last_accept = Instant::now();
                            if held.len() < STOP_CONCURRENCY {
                                continue;
                            }
                            // A bounded client cannot open another stop before
                            // one of the held stops is answered.
                            std::thread::sleep(Duration::from_millis(100));
                            if let Ok((mut extra, _)) = listener.accept() {
                                let index = read_stop(&mut extra);
                                held.push((index, extra));
                                peak = peak.max(held.len());
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            if held.is_empty() || last_accept.elapsed() < Duration::from_millis(300)
                            {
                                std::thread::sleep(Duration::from_millis(2));
                                continue;
                            }
                        }
                        Err(e) => panic!("{e}"),
                    }
                    for (index, mut socket) in held.drain(..) {
                        if fail && (index == 0 || index == 31) {
                            reply(&mut socket, "500 Failed", "private-stop-canary");
                        } else if index == 1 {
                            reply(&mut socket, "304 Not Modified", "");
                        } else {
                            reply(&mut socket, "204 No Content", "");
                        }
                    }
                }
                (seen.len(), peak)
            });
            let transport = Transport::new(&path, Duration::from_secs(10)).unwrap();
            let stops = ids(32);
            let result = batch(
                &transport.client,
                &stops,
                Instant::now() + Duration::from_secs(20),
            );
            assert_eq!(result.is_err(), fail);
            if fail {
                let failure = result.err().unwrap();
                let failed = failure
                    .failures
                    .iter()
                    .map(|item| (item.id.clone(), item.stage))
                    .collect::<Vec<_>>();
                assert_eq!(
                    failed,
                    vec![
                        (stops[0].0.clone(), StopFailureStage::Response),
                        (stops[31].0.clone(), StopFailureStage::Response),
                    ]
                );
                assert_eq!(failure.error.code, "engine_rejected");
                assert!(
                    !serde_json::to_string(&failure.error)
                        .unwrap()
                        .contains("private-stop-canary")
                );
            }
            assert_eq!(server.join().unwrap(), (32, STOP_CONCURRENCY));
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn refused_connects_retry_until_the_engine_listens_and_each_stop_arrives_once() {
        let path = socket_path("late");
        let bound = path.clone();
        let server = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            let listener = UnixListener::bind(&bound).unwrap();
            let mut seen = BTreeSet::new();
            while seen.len() < 14 {
                let (mut socket, _) = listener.accept().unwrap();
                let index = read_stop(&mut socket);
                assert!(seen.insert(index), "stop {index} was replayed");
                reply(&mut socket, "204 No Content", "");
            }
            seen.len()
        });
        let transport = Transport::new(&path, Duration::from_secs(10)).unwrap();
        batch(
            &transport.client,
            &ids(14),
            Instant::now() + Duration::from_secs(10),
        )
        .unwrap_or_else(|failure| panic!("{:?}", failure.error));
        assert_eq!(server.join().unwrap(), 14);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn unavailable_socket_reports_connect_after_retrying_only_within_the_deadline() {
        let path = socket_path("missing");
        let transport = Transport::new(&path, Duration::from_secs(1)).unwrap();
        let id = "a".repeat(64);
        let started = Instant::now();
        // Room for the first attempt and at least one retry with the full retry budget, so
        // only a connect failure can end it; the bound logic itself is checked without a
        // socket below.
        let failure = batch(
            &transport.client,
            &[(id.clone(), 0)],
            Instant::now() + Duration::from_millis(1_500),
        )
        .err()
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(failure.error.code, "engine_protocol");
        assert_eq!(failure.failures.len(), 1);
        assert_eq!(failure.failures[0].id, id);
        assert_eq!(failure.failures[0].stage, StopFailureStage::Connect);
    }

    thread_local! {
        /// A virtual clock for `attempt`: only the injected pause and send move it.
        static VIRTUAL: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    }
    fn virtual_now() -> Instant {
        VIRTUAL.with(|clock| clock.get().expect("virtual clock set"))
    }
    fn virtual_advance(by: Duration) {
        VIRTUAL.with(|clock| clock.set(Some(virtual_now() + by)));
    }
    fn virtual_policy(pause: fn(Duration)) -> Policy {
        Policy {
            concurrency: 1,
            connect_window: Duration::from_secs(30),
            backoff_start: Duration::from_millis(25),
            backoff_max: Duration::from_millis(500),
            retry_min_budget: Duration::from_millis(250),
            pause,
            now: virtual_now,
        }
    }

    #[test]
    fn a_connect_retry_never_starts_without_its_budget_and_the_deadline_reports_connect() {
        // HACK-2368: only connect failures were seen and the deadline ends the retries, so
        // the stop never reached the engine and the stage is the last connect failure. No
        // retry starts with less than its budget, so none can end in an ambiguous timeout.
        // Virtual time: each send takes 5 ms, and the pause either sleeps exactly or
        // oversleeps the way a loaded host does.
        let exact: fn(Duration) = virtual_advance;
        let oversleep: fn(Duration) =
            |backoff| virtual_advance(backoff * 3 + Duration::from_millis(20));
        for (pause, expected_sends) in [(exact, 5), (oversleep, 3)] {
            let base = Instant::now();
            VIRTUAL.with(|clock| clock.set(Some(base)));
            let budgets = std::cell::RefCell::new(Vec::new());
            let policy = virtual_policy(pause);
            let outcome = attempt(
                0,
                base + Duration::from_millis(700),
                policy,
                &AtomicBool::new(false),
                &|_, remaining| {
                    budgets.borrow_mut().push(remaining);
                    virtual_advance(Duration::from_millis(5));
                    connect_failure(StopFailureStage::Connect)
                },
            );
            assert_eq!(outcome.unwrap_err().1, StopFailureStage::Connect);
            let budgets = budgets.into_inner();
            assert_eq!(budgets.len(), expected_sends, "{budgets:?}");
            assert!(
                budgets[1..]
                    .iter()
                    .all(|remaining| *remaining >= policy.retry_min_budget),
                "a retry started without its budget: {budgets:?}"
            );
        }
        // A pause that overslept past the budget ends the retries with the connect failure.
        let base = Instant::now();
        VIRTUAL.with(|clock| clock.set(Some(base)));
        let sends = std::cell::Cell::new(0);
        let outcome = attempt(
            0,
            base + Duration::from_millis(700),
            virtual_policy(|_| virtual_advance(Duration::from_millis(600))),
            &AtomicBool::new(false),
            &|_, _| {
                sends.set(sends.get() + 1);
                connect_failure(StopFailureStage::Connect)
            },
        );
        assert_eq!(outcome.unwrap_err().1, StopFailureStage::Connect);
        assert_eq!(sends.get(), 1);
        // A first attempt always runs, however little is left, and reports its own stage.
        let base = Instant::now();
        VIRTUAL.with(|clock| clock.set(Some(base)));
        let outcome = attempt(
            0,
            base + Duration::from_millis(10),
            virtual_policy(virtual_advance),
            &AtomicBool::new(false),
            &|_, _| connect_failure(StopFailureStage::ConnectTimeout),
        );
        assert_eq!(outcome.unwrap_err().1, StopFailureStage::ConnectTimeout);
        // With no connect failure recorded, an expired deadline still reports Deadline.
        let base = Instant::now();
        VIRTUAL.with(|clock| clock.set(Some(base + Duration::from_millis(1))));
        let outcome: Result<(), _> = attempt(
            0,
            base,
            virtual_policy(virtual_advance),
            &AtomicBool::new(false),
            &|_, _| panic!("no send after the deadline"),
        );
        assert_eq!(outcome.unwrap_err().1, StopFailureStage::Deadline);
    }

    #[test]
    fn connect_failures_for_some_of_fourteen_stops_retry_within_the_bound_without_replay() {
        let stops = ids(14);
        let attempts = (0..14).map(|_| AtomicUsize::new(0)).collect::<Vec<_>>();
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        dispatch(
            &stops,
            Instant::now() + Duration::from_secs(10),
            quick(Duration::from_secs(5)),
            |index, _| {
                let attempt = attempts[index].fetch_add(1, Ordering::SeqCst);
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(5));
                active.fetch_sub(1, Ordering::SeqCst);
                match index {
                    2 | 5 | 9 if attempt < 3 => connect_failure(StopFailureStage::Connect),
                    11 if attempt == 0 => connect_failure(StopFailureStage::ConnectTimeout),
                    _ => Ok(()),
                }
            },
        )
        .unwrap_or_else(|failure| panic!("{:?}", failure.error));
        let attempts = attempts
            .iter()
            .map(|count| count.load(Ordering::SeqCst))
            .collect::<Vec<_>>();
        assert_eq!(attempts, vec![1, 1, 4, 1, 1, 4, 1, 1, 1, 4, 1, 2, 1, 1]);
        assert!(peak.load(Ordering::SeqCst) <= STOP_CONCURRENCY);
        assert!(peak.load(Ordering::SeqCst) > 1, "stops became sequential");
    }

    #[test]
    fn persistent_connect_failures_record_only_unreachable_stops_as_resumable_progress() {
        let stops = ids(14);
        let attempts = (0..14).map(|_| AtomicUsize::new(0)).collect::<Vec<_>>();
        let failure = dispatch(
            &stops,
            Instant::now() + Duration::from_secs(10),
            quick(Duration::from_millis(50)),
            |index, _| {
                attempts[index].fetch_add(1, Ordering::SeqCst);
                if index == 3 || index == 8 {
                    connect_failure(StopFailureStage::Connect)
                } else {
                    Ok(())
                }
            },
        )
        .err()
        .unwrap();
        assert_eq!(failure.error.code, "engine_protocol");
        let failed = failure
            .failures
            .iter()
            .map(|item| (item.id.clone(), item.stage))
            .collect::<Vec<_>>();
        assert_eq!(
            failed,
            vec![
                (stops[3].0.clone(), StopFailureStage::Connect),
                (stops[8].0.clone(), StopFailureStage::Connect),
            ]
        );
        for (index, count) in attempts.iter().enumerate() {
            let count = count.load(Ordering::SeqCst);
            if index == 3 || index == 8 {
                assert!(count >= 1);
            } else {
                assert_eq!(count, 1, "stop {index} was replayed");
            }
        }
    }

    #[test]
    fn deadline_passing_during_connect_backoff_keeps_the_connect_stage() {
        fn oversleep(backoff: Duration) {
            std::thread::sleep(backoff + Duration::from_millis(80));
        }
        let stops = ids(1);
        let attempts = AtomicUsize::new(0);
        let failure = dispatch(
            &stops,
            Instant::now() + Duration::from_millis(40),
            Policy {
                pause: oversleep,
                ..quick(Duration::from_secs(5))
            },
            |_, _| {
                attempts.fetch_add(1, Ordering::SeqCst);
                connect_failure(StopFailureStage::ConnectTimeout)
            },
        )
        .err()
        .unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(failure.error.code, "engine_protocol");
        assert_eq!(failure.failures.len(), 1);
        assert_eq!(failure.failures[0].stage, StopFailureStage::ConnectTimeout);
    }

    #[test]
    fn non_connect_failures_are_never_retried_and_keep_their_stage() {
        let stops = ids(6);
        let attempts = (0..6).map(|_| AtomicUsize::new(0)).collect::<Vec<_>>();
        let failure = dispatch(
            &stops,
            Instant::now() + Duration::from_secs(10),
            quick(Duration::from_secs(5)),
            |index, _| {
                attempts[index].fetch_add(1, Ordering::SeqCst);
                match index {
                    1 => connect_failure(StopFailureStage::Timeout),
                    2 => connect_failure(StopFailureStage::Transport),
                    4 => connect_failure(StopFailureStage::Response),
                    _ => Ok(()),
                }
            },
        )
        .err()
        .unwrap();
        assert!(
            attempts
                .iter()
                .all(|count| count.load(Ordering::SeqCst) == 1)
        );
        let stages = failure
            .failures
            .iter()
            .map(|item| item.stage)
            .collect::<Vec<_>>();
        assert_eq!(
            stages,
            vec![
                StopFailureStage::Timeout,
                StopFailureStage::Transport,
                StopFailureStage::Response,
            ]
        );
    }

    #[test]
    fn expired_batch_and_panicked_worker_keep_fixed_stages() {
        let path = socket_path("deadline");
        let transport = Transport::new(&path, Duration::from_secs(1)).unwrap();
        let failure = batch(
            &transport.client,
            &[("a".repeat(64), 0)],
            Instant::now() - Duration::from_secs(1),
        )
        .err()
        .unwrap();
        assert_eq!(failure.failures[0].stage, StopFailureStage::Deadline);
        let stops = ids(8);
        let failure = dispatch(
            &stops,
            Instant::now() + Duration::from_secs(10),
            quick(Duration::from_secs(5)),
            |index, _| {
                assert!(index != 4, "private worker panic");
                Ok(())
            },
        )
        .err()
        .unwrap();
        assert_eq!(failure.error.code, "engine_protocol");
        assert_eq!(failure.failures.len(), 1);
        assert_eq!(failure.failures[0].id, stops[4].0);
        assert_eq!(failure.failures[0].stage, StopFailureStage::Worker);
        assert!(
            !serde_json::to_string(&failure.error)
                .unwrap()
                .contains("private worker panic")
        );
    }

    #[test]
    fn accepted_stop_without_reply_reports_timeout_without_replay() {
        let path = socket_path("timeout");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (_socket, _) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_millis(250));
        });
        let transport = Transport::new(&path, Duration::from_secs(1)).unwrap();
        let id = "b".repeat(64);
        let failure = batch(
            &transport.client,
            &[(id.clone(), 0)],
            Instant::now() + Duration::from_millis(80),
        )
        .err()
        .unwrap();
        assert_eq!(failure.failures.len(), 1);
        assert_eq!(failure.failures[0].id, id);
        assert_eq!(failure.failures[0].stage, StopFailureStage::Timeout);
        server.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
}
