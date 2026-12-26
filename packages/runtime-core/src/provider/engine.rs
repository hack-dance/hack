//! Docker HTTP is pinned to the verified private Unix socket. No contexts, proxies,
//! redirects, TCP fallback or transparent retries participate in engine requests.
use super::{
    artifact,
    lifecycle::{ObservedGuest, OwnedGuest},
};
use crate::{Candidate, CandidateError};
use reqwest::{Method, blocking::Client};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(in crate::provider) mod changes;
#[cfg(all(test, target_os = "macos"))]
pub(in crate::provider) mod command_lease_tests;
#[cfg(any(target_os = "macos", test))]
mod exec_io;
#[cfg(test)]
pub(super) mod fixture;
pub(in crate::provider) mod inspection;
#[cfg(any(target_os = "macos", test))]
pub(in crate::provider) mod interactive_exec;
#[cfg(any(target_os = "macos", test))]
pub(in crate::provider) mod log_follow;
pub(in crate::provider) mod pause;
#[cfg(any(all(target_os = "macos", feature = "environment-launcher"), test))]
mod private_service_exec;
#[cfg(any(target_os = "macos", test))]
pub(super) mod relay_exec;
mod service_exec;
// Read by the macOS-only Compose one-off job path.
#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
pub(in crate::provider) use service_exec::Capture;
mod stop;
#[cfg(test)]
pub(in crate::provider) use stop::StopFailure;
#[cfg(all(
    test,
    target_os = "macos",
    target_arch = "aarch64",
    feature = "environment-launcher"
))]
pub(in crate::provider) use stop::with_test_stop_socket;
pub(in crate::provider) use stop::{StopBatchFailure, StopTiming};

const MAX_BODY: u64 = 4 * 1024 * 1024;

/// Validate an engine RFC 3339 timestamp syntax across all targets.
pub(in crate::provider) fn valid_timestamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    let date = if let Some(date) = text.strip_suffix('Z') {
        date.as_bytes()
    } else if bytes.len() >= 25 {
        let offset = &bytes[bytes.len() - 6..];
        if !matches!(offset[0], b'+' | b'-')
            || offset[3] != b':'
            || ![offset[1], offset[2], offset[4], offset[5]]
                .iter()
                .all(u8::is_ascii_digit)
        {
            return false;
        }
        &bytes[..bytes.len() - 6]
    } else {
        return false;
    };
    if !(date.len() == 19 || (21..=29).contains(&date.len())) {
        return false;
    }
    date.iter().enumerate().all(|(i, ch)| match i {
        4 | 7 => *ch == b'-',
        10 => *ch == b'T',
        13 | 16 => *ch == b':',
        19 => *ch == b'.',
        _ => ch.is_ascii_digit(),
    })
}
const ENGINE_CACHE_CAPACITY: usize = 8;
/// Keep mutating HTTP requests (`POST`/`PUT`/`DELETE` or requests with a body)
/// off the idle connection pool: `Client` uses `retry::never()` so a half-closed
/// UDS connection dropped by `dockerd` or the VM relay can never fail a mutation
/// as uncertain. Read-only `GET` requests use a separate bounded keep-alive pool
/// (`ENGINE_READ_POOL_MAX_IDLE_PER_HOST`) so high-frequency inspections reuse
/// warm host->vsock->guest->dockerd connections instead of dialing a fresh vsock
/// bridge per call. Hyper's pool evicts idle sockets that have received EOF
/// before checkout; any transport error after dispatch still fails closed and
/// evicts the cache entry without replaying.
const ENGINE_POOL_MAX_IDLE_PER_HOST: usize = 0;
const ENGINE_READ_POOL_MAX_IDLE_PER_HOST: usize = 4;
const ENGINE_READ_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct EngineCacheKey {
    socket: PathBuf,
    socket_dev: u64,
    socket_ino: u64,
    boot_id: String,
    incarnation: String,
}

impl EngineCacheKey {
    fn for_socket(socket: PathBuf, boot_id: String, incarnation: String) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(&socket).ok()?;
        Some(Self {
            socket,
            socket_dev: meta.dev(),
            socket_ino: meta.ino(),
            boot_id,
            incarnation,
        })
    }

    fn socket_matches_disk(&self) -> bool {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(&self.socket)
            .is_ok_and(|meta| meta.dev() == self.socket_dev && meta.ino() == self.socket_ino)
    }
}

struct CachedEngine {
    client: Client,
    read_client: Client,
    info: Option<EngineInfo>,
    last_used: u64,
}

#[derive(Default)]
struct EngineCache {
    entries: HashMap<EngineCacheKey, CachedEngine>,
    clock: u64,
}

impl EngineCache {
    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn get_or_insert_clients(
        &mut self,
        key: &EngineCacheKey,
        build: impl FnOnce() -> Result<(Client, Client), CandidateError>,
    ) -> Result<(Client, Client), CandidateError> {
        let tick = self.next_tick();
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_used = tick;
            return Ok((entry.client.clone(), entry.read_client.clone()));
        }
        let (client, read_client) = build()?;
        if self.entries.len() >= ENGINE_CACHE_CAPACITY
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(
            key.clone(),
            CachedEngine {
                client: client.clone(),
                read_client: read_client.clone(),
                info: None,
                last_used: tick,
            },
        );
        Ok((client, read_client))
    }

    fn get_info(&mut self, key: &EngineCacheKey) -> Option<EngineInfo> {
        let tick = self.next_tick();
        let entry = self.entries.get_mut(key)?;
        entry.last_used = tick;
        entry.info.clone()
    }

    fn set_info(&mut self, key: &EngineCacheKey, info: &EngineInfo) {
        let tick = self.next_tick();
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_used = tick;
            entry.info = Some(info.clone());
        }
    }

    fn evict(&mut self, key: &EngineCacheKey) {
        self.entries.remove(key);
    }
}

fn engine_cache() -> &'static Mutex<EngineCache> {
    static CACHE: OnceLock<Mutex<EngineCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(EngineCache::default()))
}

fn cached_engine_info(key: Option<&EngineCacheKey>) -> Option<EngineInfo> {
    let key = key?;
    if !key.socket_matches_disk() {
        evict_engine_cache(Some(key));
        return None;
    }
    engine_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_info(key)
}

fn store_engine_info(key: Option<&EngineCacheKey>, info: &EngineInfo) {
    if let Some(key) = key {
        if !key.socket_matches_disk() {
            evict_engine_cache(Some(key));
            return;
        }
        engine_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_info(key, info);
    }
}

fn evict_engine_cache(key: Option<&EngineCacheKey>) {
    if let Some(key) = key {
        engine_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .evict(key);
    }
}

fn build_uds_client(
    socket: &Path,
    timeout: Duration,
    max_idle_per_host: usize,
    idle_timeout: Option<Duration>,
) -> Result<Client, CandidateError> {
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .unix_socket(socket.to_owned())
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(3))
        .pool_max_idle_per_host(max_idle_per_host);
    if let Some(idle) = idle_timeout {
        builder = builder.pool_idle_timeout(idle);
    }
    builder
        .build()
        .map_err(|_| failure("Cannot initialize the private engine transport."))
}

struct Transport {
    client: Client,
    read_client: Option<Client>,
    timeout: Duration,
    admission_deadline: Option<Instant>,
    observation_deadline: Option<Instant>,
    cache_key: Option<EngineCacheKey>,
}

impl Transport {
    fn new(socket: &Path, timeout: Duration) -> Result<Self, CandidateError> {
        let client = build_uds_client(socket, timeout, ENGINE_POOL_MAX_IDLE_PER_HOST, None)?;
        Ok(Self {
            client,
            read_client: None,
            timeout,
            admission_deadline: None,
            observation_deadline: None,
            cache_key: None,
        })
    }

    fn cached(key: EngineCacheKey, timeout: Duration) -> Result<Self, CandidateError> {
        let (client, read_client) = engine_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_clients(&key, || {
                let mutation =
                    build_uds_client(&key.socket, timeout, ENGINE_POOL_MAX_IDLE_PER_HOST, None)?;
                let read = build_uds_client(
                    &key.socket,
                    timeout,
                    ENGINE_READ_POOL_MAX_IDLE_PER_HOST,
                    Some(ENGINE_READ_POOL_IDLE_TIMEOUT),
                )?;
                Ok((mutation, read))
            })?;
        Ok(Self {
            client,
            read_client: Some(read_client),
            timeout,
            admission_deadline: None,
            observation_deadline: None,
            cache_key: Some(key),
        })
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, CandidateError> {
        let bytes = self.request_bytes(method, path, body)?;
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| failure("Malformed engine response; source values omitted."))
    }

    fn request_settled(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> SettledTransportResult {
        match self.request_bytes_until_classified(method, path, body, None) {
            Ok(bytes) => {
                if bytes.is_empty() {
                    return SettledTransportResult::Ok;
                }
                match serde_json::from_slice::<Value>(&bytes) {
                    Ok(_) => SettledTransportResult::Ok,
                    Err(_) => SettledTransportResult::Uncertain(failure(
                        "Malformed engine response; source values omitted.",
                    )),
                }
            }
            Err((error, true)) => SettledTransportResult::PreSendRefused(error),
            Err((error, false)) if matches!(error.code, "engine_rejected" | "engine_not_found") => {
                SettledTransportResult::HttpRejected(error)
            }
            Err((error, false)) => SettledTransportResult::Uncertain(error),
        }
    }

    fn request_bytes(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Vec<u8>, CandidateError> {
        self.request_bytes_until(method, path, body, None)
    }

    fn request_bytes_until(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        deadline: Option<Instant>,
    ) -> Result<Vec<u8>, CandidateError> {
        self.request_bytes_until_classified(method, path, body, deadline)
            .map_err(|(error, _)| error)
    }

    /// Dispatch a request reusing this transport's cached client(s) while using
    /// the caller's exact `deadline` (without clamping to `self.timeout`), for
    /// operations like `service_exec` and `service_one_off` that carry their own
    /// explicit command timeout budget.
    fn request_bytes_with_explicit_deadline(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        deadline: Instant,
    ) -> Result<Vec<u8>, CandidateError> {
        self.request_bytes_inner(method, path, body, Some(deadline), true)
            .map_err(|(error, _)| error)
    }

    fn request_bytes_until_classified(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        deadline: Option<Instant>,
    ) -> Result<Vec<u8>, (CandidateError, bool)> {
        self.request_bytes_inner(method, path, body, deadline, false)
    }

    fn request_bytes_inner(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        deadline: Option<Instant>,
        explicit_deadline_only: bool,
    ) -> Result<Vec<u8>, (CandidateError, bool)> {
        if !path.starts_with('/')
            || path.starts_with("//")
            || path.contains('#')
            || path.bytes().any(|b| b.is_ascii_control())
        {
            return Err((failure("Invalid private engine request path."), true));
        }
        require_owned_network(&method, path, body).map_err(|error| (error, true))?;
        let requires_admission = ![Method::GET, Method::HEAD, Method::DELETE].contains(&method);
        let encoded = match body {
            Some(body) => {
                let encoded = serde_json::to_vec(body)
                    .map_err(|_| (failure("Cannot encode engine request."), true))?;
                if encoded.len() as u64 > MAX_BODY {
                    return Err((failure("Engine request exceeds 4 MiB."), true));
                }
                Some(encoded)
            }
            None => None,
        };
        // On macOS, a burst of concurrent AF_UNIX `connect(2)` calls against libkrun's
        // host vsock listener can transiently return `ECONNREFUSED` (errno 61) when the
        // listener backlog saturates. `err.is_connect()` proves the handshake failed
        // before any HTTP bytes were transmitted, so bounded pre-send backoff never
        // replays a request and strictly respects the caller's original deadlines.
        const CONNECT_BACKOFFS: [Duration; 4] = [
            Duration::from_millis(5),
            Duration::from_millis(15),
            Duration::from_millis(35),
            Duration::from_millis(75),
        ];
        // Idempotent read-only GET requests reuse warm keep-alive connections via
        // `read_client` (hyper's pool automatically drops idle sockets that have
        // received EOF before checkout). Mutations never use `read_client` and
        // never pool idle sockets.
        let use_read_pool = method == Method::GET && body.is_none() && self.read_client.is_some();
        let mut attempt = 0usize;
        let response = loop {
            // This runs after guest/admission verification and encoding, immediately
            // before dispatch. A connection wait cannot extend the original budget.
            // Cleanup observations and deletion remain possible after expiry; owned
            // stop has its separate cleanup-only batch transport and deadline.
            let default_timeout = if explicit_deadline_only {
                Duration::MAX
            } else {
                self.timeout
            };
            let timeout = request_timeout(
                default_timeout,
                requires_admission
                    .then_some(self.admission_deadline)
                    .flatten(),
                match (deadline, self.observation_deadline) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                },
            )
            .map_err(|error| (error, true))?;
            let active_client = if use_read_pool {
                self.read_client.as_ref().expect("checked read_client")
            } else {
                &self.client
            };
            let mut request = active_client
                .request(method.clone(), format!("http://hack-local{path}"))
                .timeout(timeout);
            if let Some(encoded) = &encoded {
                request = request
                    .header("Content-Type", "application/json")
                    .body(encoded.clone());
            }
            match request.send() {
                Ok(response) => break response,
                Err(err) => {
                    if let Some(&backoff) = CONNECT_BACKOFFS.get(attempt)
                        && is_transient_connect_refusal(&err)
                        && timeout > backoff
                    {
                        attempt += 1;
                        std::thread::sleep(backoff);
                        continue;
                    }
                    evict_engine_cache(self.cache_key.as_ref());
                    if err.is_connect() {
                        return Err((
                            failure(
                                "Engine connection failed before request dispatch; no request was sent.",
                            ),
                            true,
                        ));
                    }
                    return Err((
                        failure(
                            "Engine request failed or timed out; its effect may be uncertain. No request was replayed.",
                        ),
                        false,
                    ));
                }
            }
        };
        let bytes = response_bytes(response);
        if let Err(error) = &bytes
            && error.code == "engine_protocol"
        {
            evict_engine_cache(self.cache_key.as_ref());
        }
        bytes.map_err(|error| (error, false))
    }
}

fn is_transient_connect_refusal(err: &reqwest::Error) -> bool {
    if !err.is_connect() {
        return false;
    }
    let mut current: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(err);
    while let Some(source) = current {
        if let Some(io_err) = source.downcast_ref::<std::io::Error>()
            && matches!(
                io_err.kind(),
                std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::WouldBlock
            )
        {
            return true;
        }
        current = source.source();
    }
    false
}

enum SettledTransportResult {
    Ok,
    /// Proven not sent over the socket (pre-send validation/budget or `is_connect()`).
    PreSendRefused(CandidateError),
    /// Engine returned an HTTP 4xx/5xx reply, proving the handler finished.
    HttpRejected(CandidateError),
    /// Request may have reached the engine (post-connect timeout, EOF, read/write error).
    Uncertain(CandidateError),
}

/// Every container Hack creates names its network explicitly: an owned network, `none`
/// or another container's namespace. Egress pools give the engine a default bridge that
/// only BuildKit `RUN` steps may use (guest-daemon.sh); an unset, `default`, `bridge`
/// or `host` mode, or a connect to the default bridge, would put a container on it or
/// in the guest root namespace, so both refuse before dispatch.
fn require_owned_network(
    method: &Method,
    path: &str,
    body: Option<&Value>,
) -> Result<(), CandidateError> {
    if *method != Method::POST {
        return Ok(());
    }
    let route = path.split('?').next().unwrap_or(path);
    let refused = || {
        CandidateError::new(
            "engine_network_refused",
            "Containers must name an owned network or none; the engine default bridge is reserved for image builds.",
        )
    };
    if route.ends_with("/containers/create") {
        let mode = body
            .and_then(|body| body["HostConfig"]["NetworkMode"].as_str())
            .unwrap_or("");
        if mode.is_empty() || ["default", "bridge", "host"].contains(&mode) {
            return Err(refused());
        }
    }
    if route.ends_with("/networks/bridge/connect") {
        return Err(refused());
    }
    Ok(())
}

// One minimum budget reaches dispatch. A later explicit deadline cannot replace
// an earlier mutation-admission deadline; cleanup admission exemptions stay above.
fn request_timeout(
    default: Duration,
    admission: Option<Instant>,
    explicit: Option<Instant>,
) -> Result<Duration, CandidateError> {
    let mut timeout = default;
    for deadline in admission.into_iter().chain(explicit) {
        timeout = timeout.min(super::managed_environment::remaining_until(deadline)?);
    }
    Ok(timeout)
}

fn response_bytes(mut response: reqwest::blocking::Response) -> Result<Vec<u8>, CandidateError> {
    let status = response.status();
    if response.content_length().is_some_and(|n| n > MAX_BODY) {
        return Err(failure("Engine response exceeds 4 MiB."));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut response)
        .take(MAX_BODY + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| failure("Engine response was interrupted; no request was replayed."))?;
    if bytes.len() as u64 > MAX_BODY {
        return Err(failure("Engine response exceeds 4 MiB."));
    }
    if !status.is_success() {
        let category = rejection_category(&bytes);
        return Err(CandidateError::new(
            if status.as_u16() == 404 {
                "engine_not_found"
            } else {
                "engine_rejected"
            },
            format!(
                "Private engine returned HTTP {} ({category}). Response values are omitted.",
                status.as_u16()
            ),
        ));
    }
    Ok(bytes)
}

fn rejection_category(bytes: &[u8]) -> &'static str {
    let text = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    for (needle, category) in [
        ("no space left on device", "storage-exhausted"),
        ("apparmor", "apparmor-unavailable"),
        ("seccomp", "seccomp-rejected"),
        ("cgroup", "cgroup-rejected"),
        ("nanocpu", "cpu-quota-rejected"),
        ("no command", "command-missing"),
        ("executable file not found", "executable-missing"),
        ("no matching entries in passwd", "container-user-missing"),
        ("ttrpc: closed", "runtime-channel-closed"),
        ("permission denied", "permission-denied"),
        ("read-only file system", "read-only-filesystem"),
        ("no such file or directory", "path-missing"),
        ("mount", "mount-rejected"),
        ("oci runtime", "oci-runtime-rejected"),
        ("content-type", "content-type-rejected"),
    ] {
        if text.contains(needle) {
            return category;
        }
    }
    "unclassified"
}

fn failure(message: impl Into<crate::ErrorMessage>) -> CandidateError {
    CandidateError::new("engine_protocol", message)
}

/// The end of a service command's lease wait: its caller's `deadline`, or `wait`
/// after `now`, whichever comes first.
pub(in crate::provider) fn command_lease_deadline(
    now: Instant,
    deadline: Instant,
    wait: Duration,
) -> Instant {
    deadline.min(now + wait)
}

/// A bounded lease wait that ended before any attempt saw the lease busy.
fn lease_expired() -> CandidateError {
    CandidateError::new(
        "provider_busy",
        "Provider lease acquisition expired before admission.",
    )
}

/// A caller cancelled a bounded lease wait (an owner signal, a disconnected
/// client); nothing was admitted.
#[cfg(target_os = "macos")]
pub(in crate::provider) fn acquisition_cancelled() -> CandidateError {
    CandidateError::new(
        "provider_acquisition_cancelled",
        "Provider acquisition was cancelled before admission.",
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EngineInfo {
    pub version: String,
    pub api_version: String,
    pub operating_system: String,
    pub architecture: String,
    pub transport: &'static str,
}

/// The connection capability selected before any graph effect is admitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConnectionMode {
    Allocation,
    Cleanup,
}

impl ConnectionMode {
    fn from_cleanup(cleanup_only: bool) -> Self {
        if cleanup_only {
            Self::Cleanup
        } else {
            Self::Allocation
        }
    }

    pub(super) fn admit(self, method: &Method) -> Result<(), CandidateError> {
        if self == Self::Cleanup && ![Method::GET, Method::HEAD, Method::DELETE].contains(method) {
            return Err(failure(
                "A cleanup connection cannot allocate or start resources.",
            ));
        }
        Ok(())
    }
}

pub(super) struct Engine<'a> {
    guest: OwnedGuest<'a>,
    transport: Transport,
    cleanup_only: bool,
    #[cfg(feature = "native-config-plan")]
    tool_lifetime: super::guest_tool::Lifetime,
}

impl<'a> Engine<'a> {
    #[cfg(test)]
    pub(super) fn receipt_only_fixture(candidate: &'a Candidate) -> Result<Self, CandidateError> {
        Ok(Self {
            guest: OwnedGuest::receipt_only_fixture(candidate)?,
            transport: Transport::new(
                &candidate.state_root.join("no-test-engine.sock"),
                Duration::from_secs(1),
            )?,
            cleanup_only: true,
            #[cfg(feature = "native-config-plan")]
            tool_lifetime: super::guest_tool::Lifetime::default(),
        })
    }

    #[cfg(feature = "native-config-plan")]
    pub(in crate::provider) fn tool_lifetime(&self) -> &super::guest_tool::Lifetime {
        &self.tool_lifetime
    }
    #[cfg(feature = "native-config-plan")]
    pub(in crate::provider) fn request_until(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        deadline: Instant,
    ) -> Result<Value, CandidateError> {
        ConnectionMode::from_cleanup(self.cleanup_only).admit(&method)?;
        self.guest.verify()?;
        if ![Method::GET, Method::HEAD, Method::DELETE].contains(&method) {
            self.guest.before_effect()?;
        }
        self.before_removal(&method, path, Some(deadline));
        let bytes = self
            .transport
            .request_bytes_until(method, path, body, Some(deadline));
        self.guest.verify()?;
        if Instant::now() >= deadline {
            return Err(failure(
                "Private engine deadline expired; outcome remains uncertain.",
            ));
        }
        let bytes = bytes?;
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| failure("Malformed engine response; values omitted."))
    }
    /// Stream one verified archive to the engine's loader. `timeout` bounds the whole
    /// upload and import; callers scale it with the archive size.
    pub(super) fn load_image_archive(
        &self,
        archive: reqwest::blocking::Body,
        timeout: Duration,
    ) -> Result<(), CandidateError> {
        if self.cleanup_only {
            return Err(failure("A cleanup connection cannot load images."));
        }
        self.guest.verify()?;
        self.guest.before_effect()?;
        let response = match self
            .transport
            .client
            .post("http://hack-local/v1.53/images/load?quiet=true")
            .header("Content-Type", "application/x-tar")
            .timeout(timeout)
            .body(archive)
            .send()
        {
            Ok(response) => response,
            Err(_) => {
                evict_engine_cache(self.transport.cache_key.as_ref());
                return Err(failure(
                    "Image load reply was lost or timed out; no request was replayed.",
                ));
            }
        };
        let bytes = match response_bytes(response) {
            Ok(bytes) => bytes,
            Err(error) => {
                if error.code == "engine_protocol" {
                    evict_engine_cache(self.transport.cache_key.as_ref());
                }
                return Err(error);
            }
        };
        for line in bytes.split(|b| *b == b'\n').filter(|b| !b.is_empty()) {
            let value: Value = serde_json::from_slice(line)
                .map_err(|_| failure("Malformed image-load response."))?;
            if value.get("error").is_some() || value.get("errorDetail").is_some() {
                return Err(failure(
                    "Private image load failed; response values are omitted.",
                ));
            }
        }
        self.guest.verify()?;
        Ok(())
    }
    #[cfg(test)]
    pub(super) fn job_events(
        &self,
        job: &str,
        since: u64,
        until: u64,
    ) -> Result<Vec<String>, CandidateError> {
        if job.len() != 64 || !job.bytes().all(|b| b.is_ascii_hexdigit()) || until < since {
            return Err(failure("Invalid job event boundary."));
        }
        self.guest.verify()?;
        let path = format!(
            "/v1.53/events?since={since}&until={until}&filters=%7B%22label%22%3A%5B%22io.hack-local.job%3D{job}%22%5D%7D"
        );
        let bytes = self.transport.request_bytes(Method::GET, &path, None)?;
        let mut events = Vec::new();
        for line in bytes.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
            let value: Value =
                serde_json::from_slice(line).map_err(|_| failure("Malformed job event."))?;
            if value["Actor"]["Attributes"]["io.hack-local.job"] != job {
                return Err(failure("Foreign job event."));
            }
            events.push(
                value["Action"]
                    .as_str()
                    .ok_or_else(|| failure("Missing event action."))?
                    .to_owned(),
            );
        }
        self.guest.verify()?;
        Ok(events)
    }
    pub(super) fn probe_status(&self, id: &str) -> Result<Option<String>, CandidateError> {
        read_probe_status(&self.transport, id, || self.guest.verify())
    }
    #[cfg(target_os = "macos")]
    pub(in crate::provider) fn job_logs(
        &self,
        id: &str,
    ) -> Result<(Vec<u8>, Vec<u8>, bool), CandidateError> {
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(failure("Invalid job container identity."));
        }
        self.guest.verify()?;
        let bytes = self.transport.request_bytes(
            Method::GET,
            &format!("/v1.53/containers/{id}/logs?stdout=true&stderr=true&tail=all"),
            None,
        )?;
        let result = service_exec::decode(&bytes)?;
        self.guest.verify()?;
        Ok(result)
    }
    pub(super) fn logs(&self, id: &str) -> Result<(String, String, bool), CandidateError> {
        self.logs_with_tail(id, "all")
    }
    /// Bounded per-stream tail for callers that keep the streams apart. Built from
    /// the same whole-line, newest-first selection as `logs_tail_lines`;
    /// each stream also stays within [`LOG_STREAM_BUDGET`] (see [`stream_tail`]).
    #[cfg(all(feature = "native-config-plan", any(target_os = "macos", test)))]
    pub(super) fn logs_tail(
        &self,
        id: &str,
        tail: u16,
    ) -> Result<(String, String, bool), CandidateError> {
        if !(1..=1000).contains(&tail) {
            return Err(failure("Container log tail must be from 1 to 1000."));
        }
        stream_tail(&self.logs_bytes(id, &tail.to_string())?)
    }
    /// Bounded tail in engine order, which interleaves stdout and stderr by time.
    /// Whole lines are kept newest first; see [`LogTail`]. macOS reads lease-free
    /// through `Observer::logs_tail_lines` instead.
    #[cfg(not(target_os = "macos"))]
    pub(super) fn logs_tail_lines(&self, id: &str, tail: u16) -> Result<LogTail, CandidateError> {
        if !(1..=1000).contains(&tail) {
            return Err(failure("Container log tail must be from 1 to 1000."));
        }
        let bytes = self.logs_bytes(id, &tail.to_string())?;
        decode_log_lines(&bytes)
    }
    /// Raw multiplexed frames of a container's last `tail` lines, within the 4 MiB
    /// response bound. Unlike [`Self::logs_tail`] this keeps the end of each stream;
    /// the caller decodes and bounds it and must never persist the bytes.
    #[cfg(target_os = "macos")]
    pub(super) fn logs_tail_frames(&self, id: &str, tail: u16) -> Result<Vec<u8>, CandidateError> {
        if !(1..=1000).contains(&tail) {
            return Err(failure("Container log tail must be from 1 to 1000."));
        }
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(failure("Invalid container log identity."));
        }
        self.guest.verify()?;
        let bytes = self.transport.request_bytes(
            Method::GET,
            &format!("/v1.53/containers/{id}/logs?stdout=true&stderr=true&tail={tail}"),
            None,
        )?;
        self.guest.verify()?;
        Ok(bytes)
    }
    fn logs_with_tail(
        &self,
        id: &str,
        tail: &str,
    ) -> Result<(String, String, bool), CandidateError> {
        decode_logs(&self.logs_bytes(id, tail)?)
    }
    fn logs_bytes(&self, id: &str, tail: &str) -> Result<Vec<u8>, CandidateError> {
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(failure("Invalid container log identity."));
        }
        self.guest.verify()?;
        let bytes = self.transport.request_bytes(
            Method::GET,
            &format!("/v1.53/containers/{id}/logs?stdout=true&stderr=true&tail={tail}"),
            None,
        )?;
        self.guest.verify()?;
        Ok(bytes)
    }
    pub(super) fn guest(&self) -> &OwnedGuest<'a> {
        &self.guest
    }
    pub(super) fn connect(candidate: &'a Candidate) -> Result<Self, CandidateError> {
        Self::connect_mode(candidate, false)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn connect_in_mode(
        candidate: &'a Candidate,
        mode: ConnectionMode,
    ) -> Result<Self, CandidateError> {
        Self::connect_mode(candidate, mode == ConnectionMode::Cleanup)
    }

    /// Wait only for the mutation lease. A busy acquisition admits no operation;
    /// other verification or transport failures are returned without replay.
    #[cfg(target_os = "macos")]
    pub(super) fn connect_until(
        candidate: &'a Candidate,
        deadline: std::time::Instant,
        cancelled: impl Fn() -> bool,
    ) -> Result<Self, CandidateError> {
        Self::connect_for_start(candidate, ConnectionMode::Allocation, deadline, &|| {
            if cancelled() {
                Err(acquisition_cancelled())
            } else {
                Ok(())
            }
        })
    }

    pub(super) fn connect_for_start(
        candidate: &'a Candidate,
        mode: ConnectionMode,
        deadline: std::time::Instant,
        check: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<Self, CandidateError> {
        let engine = super::state::wait_for_acquisition(
            deadline,
            check,
            || Self::connect_mode(candidate, mode == ConnectionMode::Cleanup),
            lease_expired,
        )?;
        check()?;
        Ok(engine)
    }

    pub(super) fn connect_cleanup(candidate: &'a Candidate) -> Result<Self, CandidateError> {
        Self::connect_mode(candidate, true)
    }

    /// Startup's read/proof operations can wait for the existing provider
    /// lease. All ownership and engine checks still run after acquisition.
    pub(super) fn connect_cleanup_for_start(
        candidate: &'a Candidate,
    ) -> Result<Self, CandidateError> {
        Self::from_guest(OwnedGuest::connect_cleanup_for_start(candidate)?, true)
    }

    /// Read-only operations share one fixed budget across connection and every query.
    #[cfg(all(target_os = "macos", feature = "native-config-plan"))]
    pub(in crate::provider) fn connect_cleanup_until(
        candidate: &'a Candidate,
        deadline: Instant,
    ) -> Result<Self, CandidateError> {
        super::managed_environment::remaining_until(deadline)?;
        Self::from_guest_until(
            OwnedGuest::connect_cleanup(candidate)?,
            true,
            Some(deadline),
        )
    }

    /// One authored service command (the owner-side native `exec`, interactive `exec`
    /// and one-off `run`, and the compose interactive exec) keeps its original budget
    /// through every engine query. Lease contention is waited out inside that same
    /// budget, for at most [`COMMAND_LEASE_WAIT`](super::lifecycle::COMMAND_LEASE_WAIT)
    /// (HACK-2669). This is deliberate: the native requester reads the owner's answer
    /// for a fixed 40 s against the owner's 30 s budget, so the wait must not extend
    /// the budget, and after a full 15 s wait the command has the other 15 s.
    /// `check` (the caller's guard: owner signals, publication and pin, or the
    /// interactive frontend's liveness) runs before every attempt and once more after
    /// acquisition, so a pending signal ends the wait within one backoff step (at most
    /// 50 ms). Waiting admits nothing; all identity checks run after acquisition.
    #[cfg(target_os = "macos")]
    pub(in crate::provider) fn connect_command_until(
        candidate: &'a Candidate,
        deadline: Instant,
        check: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<Self, CandidateError> {
        super::managed_environment::remaining_until(deadline)?;
        let lease = deadline.min(Instant::now() + super::lifecycle::COMMAND_LEASE_WAIT);
        let engine = super::state::wait_for_acquisition(
            lease,
            check,
            || Self::from_guest_until(OwnedGuest::connect(candidate)?, false, Some(deadline)),
            lease_expired,
        )?;
        check()?;
        Ok(engine)
    }

    /// The mutation lease for one finite service command on an owner's loop thread:
    /// the owner's answer to the dependency refresh that `hack exec` and `hack run`
    /// send first, and a compose `hack run`'s job. A ready foreground owner holds the
    /// lease briefly and often, so this waits while another holder has it, until
    /// `deadline` and for at most
    /// [`COMMAND_LEASE_WAIT`](super::lifecycle::COMMAND_LEASE_WAIT), instead of
    /// refusing at once (HACK-2669). It is the bounded acquisition of `connect_until`
    /// with that cap and a caller check: `check` runs before every attempt and once more after
    /// acquisition, so a caller on an owner's loop thread passes its signal and
    /// disconnect checks, and the wait ends within one backoff step of them. Waiting
    /// admits nothing; all identity checks run after acquisition, and a command never
    /// replaces or cancels the holder. The requesting process uses
    /// `connect_command_request` instead (HACK-2729).
    #[cfg(target_os = "macos")]
    pub(in crate::provider) fn connect_command(
        candidate: &'a Candidate,
        deadline: Instant,
        check: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<Self, CandidateError> {
        let lease = command_lease_deadline(
            Instant::now(),
            deadline,
            super::lifecycle::COMMAND_LEASE_WAIT,
        );
        Self::connect_for_start(candidate, ConnectionMode::Allocation, lease, check)
    }

    /// `connect_command` for the requesting process of `hack exec` (its
    /// dependency refresh and the exec itself), which waits for at most
    /// [`COMMAND_REQUEST_LEASE_WAIT`](super::lifecycle::COMMAND_REQUEST_LEASE_WAIT)
    /// so that it outlasts another project's stop (HACK-2729). That process holds
    /// nothing and serves no loop, so the longer wait delays only this command.
    /// Waiting admits nothing: on expiry its own `provider_busy` refusal (holder
    /// named) means nothing was sent to the owner and no command ran.
    pub(in crate::provider) fn connect_command_request(
        candidate: &'a Candidate,
        deadline: Instant,
        check: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<Self, CandidateError> {
        let lease = command_lease_deadline(
            Instant::now(),
            deadline,
            super::lifecycle::COMMAND_REQUEST_LEASE_WAIT,
        );
        Self::connect_for_start(candidate, ConnectionMode::Allocation, lease, check)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn connect_cleanup_wait(candidate: &'a Candidate) -> Result<Self, CandidateError> {
        #[cfg(test)]
        if fixture::active(candidate) {
            return Self::connect_mode(candidate, true);
        }
        Self::from_guest(OwnedGuest::connect_cleanup_wait(candidate)?, true)
    }

    /// The cleanup connection of a run's own owner or of its recovery: it waits for a
    /// briefly held provider lease, as the Compose owner's cleanup does, because an owner
    /// that gives up its cleanup exits with its services still bound (HACK-2715 review
    /// round 2). Other platforms, and the receipt-only test engine, connect at once.
    #[cfg(feature = "native-config-plan")]
    pub(super) fn connect_owned_cleanup(candidate: &'a Candidate) -> Result<Self, CandidateError> {
        #[cfg(test)]
        if fixture::active(candidate) {
            return Self::connect_mode(candidate, true);
        }
        #[cfg(target_os = "macos")]
        return Self::connect_cleanup_wait(candidate);
        #[cfg(not(target_os = "macos"))]
        Self::connect_cleanup(candidate)
    }

    pub(super) fn connect_maintenance(
        candidate: &'a Candidate,
        deadline: Option<Instant>,
    ) -> Result<Self, CandidateError> {
        #[cfg(test)]
        if fixture::active(candidate) {
            let _ = deadline;
            return Self::connect_mode(candidate, false);
        }
        Self::from_guest(OwnedGuest::connect_maintenance(candidate, deadline)?, false)
    }

    fn connect_mode(candidate: &'a Candidate, cleanup_only: bool) -> Result<Self, CandidateError> {
        #[cfg(test)]
        if fixture::active(candidate) {
            let mut engine = Self::receipt_only_fixture(candidate)?;
            engine.guest.enable_fixture_allocation();
            engine.cleanup_only = cleanup_only;
            engine.info()?;
            return Ok(engine);
        }
        let guest = if cleanup_only {
            OwnedGuest::connect_cleanup(candidate)?
        } else {
            OwnedGuest::connect(candidate)?
        };
        Self::from_guest(guest, cleanup_only)
    }

    fn from_guest(guest: OwnedGuest<'a>, cleanup_only: bool) -> Result<Self, CandidateError> {
        Self::from_guest_until(guest, cleanup_only, None)
    }
    fn from_guest_until(
        guest: OwnedGuest<'a>,
        cleanup_only: bool,
        deadline: Option<Instant>,
    ) -> Result<Self, CandidateError> {
        let socket = guest.engine_socket()?;
        #[cfg(test)]
        let use_cache = !fixture::active(guest.candidate());
        #[cfg(not(test))]
        let use_cache = true;
        let cache_key = use_cache
            .then(|| {
                EngineCacheKey::for_socket(
                    socket.clone(),
                    guest.boot_id().to_owned(),
                    guest.incarnation().to_owned(),
                )
            })
            .flatten();
        let mut transport = match cache_key {
            Some(key) => Transport::cached(key, Duration::from_secs(40))?,
            None => Transport::new(&socket, Duration::from_secs(40))?,
        };
        transport.observation_deadline = deadline;
        let engine = Self {
            guest,
            transport,
            cleanup_only,
            #[cfg(feature = "native-config-plan")]
            tool_lifetime: super::guest_tool::Lifetime::default(),
        };
        engine.info()?;
        Ok(engine)
    }

    pub(in crate::provider) fn is_fixture_active(&self) -> bool {
        #[cfg(test)]
        {
            fixture::active(self.guest.candidate())
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    pub(super) fn is_thread_local_fixture(&self) -> bool {
        #[cfg(test)]
        {
            fixture::thread_local_active(self.guest.candidate())
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    /// Carry the private request's original admission deadline to dispatch. This
    /// is independent of environment mounts, including requests with no values.
    #[cfg(target_os = "macos")]
    pub(in crate::provider) fn with_admission_deadline(mut self, deadline: Instant) -> Self {
        self.transport.admission_deadline = Some(deadline);
        self
    }

    pub(super) fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, CandidateError> {
        ConnectionMode::from_cleanup(self.cleanup_only).admit(&method)?;
        self.guest.verify()?;
        // Cleanup must remain possible when a capacity check blocks new allocations.
        if method != Method::GET && method != Method::HEAD && method != Method::DELETE {
            self.guest.before_effect()?;
        }
        self.before_removal(&method, path, self.transport.observation_deadline);
        #[cfg(test)]
        if fixture::active(self.guest.candidate()) {
            return fixture::request(self.guest.candidate(), method, path, body);
        }
        let value = self.transport.request(method, path, body)?;
        self.guest.verify()?;
        Ok(value)
    }

    /// A removal that can free guest storage is noted first, so the freed space can be
    /// returned to the host. Only a cleanup connection schedules a trim as it closes.
    fn before_removal(&self, method: &Method, path: &str, limit: Option<Instant>) {
        if super::lifecycle::frees_storage(method, path) {
            self.guest.before_removal(self.cleanup_only, limit);
        }
    }

    fn info(&self) -> Result<EngineInfo, CandidateError> {
        self.guest.verify()?;
        if let Some(deadline) = self.transport.observation_deadline {
            super::managed_environment::remaining_until(deadline)?;
        }
        if let Some(info) = cached_engine_info(self.transport.cache_key.as_ref()) {
            return Ok(info);
        }
        let info = decode_info(self.request(Method::GET, "/version", None)?)?;
        store_engine_info(self.transport.cache_key.as_ref(), &info);
        Ok(info)
    }
}

/// Observation exposes only fixed read-only endpoints; it cannot execute guest scripts or mutations.
/// Only an explicit not-found response permits retirement of a container-bound slot.
pub(super) fn require_container_absent(
    guest: &OwnedGuest<'_>,
    name: &str,
) -> Result<(), CandidateError> {
    guest.verify()?;
    let path = format!("/v1.53/containers/{name}/json");
    #[cfg(test)]
    let result = if fixture::active(guest.candidate()) {
        fixture::request(guest.candidate(), Method::GET, &path, None)
    } else {
        let socket = guest.engine_socket()?;
        let transport = match EngineCacheKey::for_socket(
            socket.clone(),
            guest.boot_id().to_owned(),
            guest.incarnation().to_owned(),
        ) {
            Some(key) => Transport::cached(key, Duration::from_secs(10))?,
            None => Transport::new(&socket, Duration::from_secs(10))?,
        };
        transport.request(Method::GET, &path, None)
    };
    #[cfg(not(test))]
    let result = {
        let socket = guest.engine_socket()?;
        let transport = match EngineCacheKey::for_socket(
            socket.clone(),
            guest.boot_id().to_owned(),
            guest.incarnation().to_owned(),
        ) {
            Some(key) => Transport::cached(key, Duration::from_secs(10))?,
            None => Transport::new(&socket, Duration::from_secs(10))?,
        };
        transport.request(Method::GET, &path, None)
    };
    guest.verify()?;
    match result {
        Err(e) if e.code == "engine_not_found" => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(CandidateError::new(
            "environment_container_present",
            "Remove the recorded graph container before retiring its environment allocation.",
        )),
    }
}

pub(super) struct Observer<'a> {
    guest: ObservedGuest<'a>,
    transport: Transport,
}
impl<'a> Observer<'a> {
    pub(in crate::provider) fn guest(&self) -> &ObservedGuest<'a> {
        &self.guest
    }
    pub(super) fn connect(candidate: &'a Candidate) -> Result<Self, CandidateError> {
        let guest = ObservedGuest::connect(candidate)?;
        let socket = guest.engine_socket()?;
        let transport = match guest.boot_id().ok().and_then(|boot_id| {
            EngineCacheKey::for_socket(
                socket.clone(),
                boot_id.to_owned(),
                guest.incarnation().to_owned(),
            )
        }) {
            Some(key) => Transport::cached(key, Duration::from_secs(10))?,
            None => Transport::new(&socket, Duration::from_secs(10))?,
        };
        Ok(Self { guest, transport })
    }

    /// Only the lease-free graph observation uses these, and it is macOS-only.
    #[cfg(target_os = "macos")]
    pub(super) fn incarnation(&self) -> &str {
        self.guest.incarnation()
    }

    /// One read-only engine GET, with runtime identity verified on both sides.
    #[cfg(target_os = "macos")]
    pub(super) fn get(&self, path: &str) -> Result<Value, CandidateError> {
        self.guest.verify()?;
        let value = self.transport.request(Method::GET, path, None)?;
        self.guest.verify()?;
        Ok(value)
    }

    /// The lease-free twin of `Engine::logs_tail_lines`, for finite snapshots.
    #[cfg(target_os = "macos")]
    pub(super) fn logs_tail_lines(&self, id: &str, tail: u16) -> Result<LogTail, CandidateError> {
        if !(1..=1000).contains(&tail)
            || id.len() != 64
            || !id.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(failure("Invalid container log identity."));
        }
        let path = format!("/v1.53/containers/{id}/logs?stdout=true&stderr=true&tail={tail}");
        self.guest.verify()?;
        let bytes = self.transport.request_bytes(Method::GET, &path, None)?;
        self.guest.verify()?;
        decode_log_lines(&bytes)
    }

    pub(super) fn identity_document(&self) -> Result<Value, CandidateError> {
        self.guest.verify()?;
        let result = self.transport.request(Method::GET, "/v1.53/info", None);
        self.guest.verify()?;
        result
    }

    /// Fixed read-only image endpoint. Recheck ownership on both success and
    /// 404 so an absence after a guest change cannot authorize a load.
    pub(super) fn image(&self, image: &str) -> Result<Value, CandidateError> {
        self.guest.verify()?;
        let result =
            self.transport
                .request(Method::GET, &format!("/v1.53/images/{image}/json"), None);
        self.guest.verify()?;
        result
    }

    /// Recheck after failures too: a new-boot 404 cannot prove old-boot absence.
    #[cfg(target_os = "macos")]
    pub(super) fn get_until(&self, path: &str, deadline: Instant) -> Result<Value, CandidateError> {
        self.guest.verify()?;
        let bytes = self
            .transport
            .request_bytes_until(Method::GET, path, None, Some(deadline));
        self.guest.verify()?;
        serde_json::from_slice(&bytes?)
            .map_err(|_| failure("Malformed engine response; values omitted."))
    }

    pub(super) fn storage_usage(&self) -> Result<Value, CandidateError> {
        self.info()?;
        self.guest.verify()?;
        let value = self
            .transport
            .request(Method::GET, "/v1.53/system/df?verbose=true", None)?;
        self.guest.verify()?;
        Ok(value)
    }

    pub(super) fn info(&self) -> Result<EngineInfo, CandidateError> {
        self.guest.verify()?;
        if let Some(info) = cached_engine_info(self.transport.cache_key.as_ref()) {
            return Ok(info);
        }
        let value = self.transport.request(Method::GET, "/version", None)?;
        self.guest.verify()?;
        let info = decode_info(value)?;
        store_engine_info(self.transport.cache_key.as_ref(), &info);
        Ok(info)
    }
}

fn decode_info(value: Value) -> Result<EngineInfo, CandidateError> {
    if value["Version"] != artifact::ENGINE_VERSION
        || value["Os"] != "linux"
        || value["Arch"] != "arm64"
    {
        return Err(failure(
            "Private engine version or platform does not match the pinned provider.",
        ));
    }
    let api = value["ApiVersion"]
        .as_str()
        .ok_or_else(|| failure("Missing engine API version."))?;
    if api.len() > 16 || !api.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return Err(failure("Invalid engine API version."));
    }
    Ok(EngineInfo {
        version: artifact::ENGINE_VERSION.into(),
        api_version: api.into(),
        operating_system: "linux".into(),
        architecture: "arm64".into(),
        transport: "verified-candidate-unix-socket",
    })
}

fn decode_logs(bytes: &[u8]) -> Result<(String, String, bool), CandidateError> {
    let mut offset = 0;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut truncated = false;
    while offset < bytes.len() {
        let header = bytes
            .get(offset..offset + 8)
            .ok_or_else(|| failure("Truncated container log header."))?;
        if ![1, 2].contains(&header[0]) || header[1..4] != [0, 0, 0] {
            return Err(failure("Invalid container log stream."));
        }
        let length = u32::from_be_bytes(header[4..8].try_into().expect("length field")) as usize;
        offset += 8;
        let end = offset
            .checked_add(length)
            .ok_or_else(|| failure("Invalid container log length."))?;
        let payload = bytes
            .get(offset..end)
            .ok_or_else(|| failure("Truncated container log payload."))?;
        let output = if header[0] == 1 {
            &mut stdout
        } else {
            &mut stderr
        };
        let keep = payload
            .len()
            .min((16 * 1024_usize).saturating_sub(output.len()));
        output.extend_from_slice(&payload[..keep]);
        truncated |= keep < payload.len();
        offset = end;
    }
    let stdout = bounded_log_text(&stdout, &mut truncated);
    let stderr = bounded_log_text(&stderr, &mut truncated);
    Ok((stdout, stderr, truncated))
}

/// Output stream of one log line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogStream {
    Stdout,
    Stderr,
}

/// One log line in engine order. `text` keeps its trailing newline when the
/// engine supplied one; only the final line of a stream can lack it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LogLine {
    pub stream: LogStream,
    pub text: String,
}

/// A bounded log tail. Lines are whole and in engine order, so stdout and stderr
/// interleave by time. When the selection exceeds [`LOG_TAIL_BUDGET`] JSON bytes,
/// the oldest whole lines are dropped and `truncated` is set; a line is cut only
/// when it alone exceeds the budget (or [`LOG_LINE_LIMIT`] while decoding), and
/// that also sets `truncated`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogTail {
    pub lines: Vec<LogLine>,
    pub truncated: bool,
}

impl LogTail {
    /// Per-stream text of the same retained lines.
    pub fn split(&self) -> (String, String) {
        let mut stdout = String::new();
        let mut stderr = String::new();
        for line in &self.lines {
            match line.stream {
                LogStream::Stdout => stdout.push_str(&line.text),
                LogStream::Stderr => stderr.push_str(&line.text),
            }
        }
        (stdout, stderr)
    }
}

/// JSON-encoded budget for the retained text of one tail, across both streams.
pub const LOG_TAIL_BUDGET: usize = 32 * 1024;
/// Raw bytes kept for one line while decoding; the response body is bounded too.
pub const LOG_LINE_LIMIT: usize = 64 * 1024;
/// Approximate JSON overhead of one line entry (`{"stream":"stderr","text":""},`).
const LOG_LINE_OVERHEAD: usize = 32;

fn json_text_cost(character: char) -> usize {
    match character {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        c if c <= '\u{1f}' => 6,
        c => c.len_utf8(),
    }
}

fn decode_log_lines(bytes: &[u8]) -> Result<LogTail, CandidateError> {
    struct Entry {
        stream: LogStream,
        bytes: Vec<u8>,
        clipped: bool,
    }
    let mut entries: Vec<Entry> = Vec::new();
    // Index of the unterminated line each stream is still filling.
    let mut open: [Option<usize>; 2] = [None, None];
    let mut offset = 0;
    while offset < bytes.len() {
        let header = bytes
            .get(offset..offset + 8)
            .ok_or_else(|| failure("Truncated container log header."))?;
        if ![1, 2].contains(&header[0]) || header[1..4] != [0, 0, 0] {
            return Err(failure("Invalid container log stream."));
        }
        let length = u32::from_be_bytes(header[4..8].try_into().expect("length field")) as usize;
        offset += 8;
        let end = offset
            .checked_add(length)
            .ok_or_else(|| failure("Invalid container log length."))?;
        let mut rest = bytes
            .get(offset..end)
            .ok_or_else(|| failure("Truncated container log payload."))?;
        offset = end;
        let (slot, stream) = if header[0] == 1 {
            (0, LogStream::Stdout)
        } else {
            (1, LogStream::Stderr)
        };
        while !rest.is_empty() {
            let (chunk, complete) = match rest.iter().position(|byte| *byte == b'\n') {
                Some(index) => (&rest[..=index], true),
                None => (rest, false),
            };
            rest = &rest[chunk.len()..];
            let index = *open[slot].get_or_insert_with(|| {
                entries.push(Entry {
                    stream,
                    bytes: Vec::new(),
                    clipped: false,
                });
                entries.len() - 1
            });
            let entry = &mut entries[index];
            let keep = chunk
                .len()
                .min(LOG_LINE_LIMIT.saturating_sub(entry.bytes.len()));
            entry.bytes.extend_from_slice(&chunk[..keep]);
            if keep < chunk.len() {
                entry.clipped = true;
                if complete {
                    entry.bytes.push(b'\n');
                }
            }
            if complete {
                open[slot] = None;
            }
        }
    }
    let mut truncated = entries.iter().any(|entry| entry.clipped);
    let mut lines = Vec::new();
    let mut used = 0;
    for entry in entries.iter().rev() {
        let text = String::from_utf8_lossy(&entry.bytes);
        let cost = LOG_LINE_OVERHEAD + text.chars().map(json_text_cost).sum::<usize>();
        if used + cost <= LOG_TAIL_BUDGET {
            used += cost;
            lines.push(LogLine {
                stream: entry.stream,
                text: text.into_owned(),
            });
            continue;
        }
        truncated = true;
        if lines.is_empty() {
            // The newest line alone exceeds the budget: keep its start.
            let mut clipped = String::new();
            let mut cost = LOG_LINE_OVERHEAD;
            for character in text.chars() {
                cost += json_text_cost(character);
                if cost > LOG_TAIL_BUDGET {
                    break;
                }
                clipped.push(character);
            }
            lines.push(LogLine {
                stream: entry.stream,
                text: clipped,
            });
        }
        break;
    }
    lines.reverse();
    Ok(LogTail { lines, truncated })
}

/// JSON-encoded budget of one stream's text in the per-stream logs contract,
/// including its quotes. The authored logs validators refuse a larger stream.
#[cfg(any(test, all(feature = "native-config-plan", target_os = "macos")))]
pub const LOG_STREAM_BUDGET: usize = 16 * 1024 + 2;

/// Per-stream tail: the whole-line, newest-first selection of [`decode_log_lines`],
/// with each stream bounded to [`LOG_STREAM_BUDGET`] by [`newest_stream_text`].
#[cfg(any(test, all(feature = "native-config-plan", target_os = "macos")))]
pub(in crate::provider) fn stream_tail(
    bytes: &[u8],
) -> Result<(String, String, bool), CandidateError> {
    let tail = decode_log_lines(bytes)?;
    let (stdout, stderr) = tail.split();
    let mut truncated = tail.truncated;
    let stdout = newest_stream_text(&stdout, &mut truncated);
    let stderr = newest_stream_text(&stderr, &mut truncated);
    Ok((stdout, stderr, truncated))
}

/// Keep the newest text of one stream within [`LOG_STREAM_BUDGET`]. Older whole
/// lines are dropped first; only a newest line that alone exceeds the budget is
/// cut, keeping its most recent characters. Any drop sets `truncated`.
#[cfg(any(test, all(feature = "native-config-plan", target_os = "macos")))]
fn newest_stream_text(text: &str, truncated: &mut bool) -> String {
    let mut encoded = 2;
    let mut start = text.len();
    for (index, character) in text.char_indices().rev() {
        encoded += json_text_cost(character);
        if encoded > LOG_STREAM_BUDGET {
            *truncated = true;
            let kept = &text[start..];
            // Start at a line boundary when a whole newer line follows the cut.
            if !text[..start].ends_with('\n')
                && let Some(newline) = kept.find('\n')
                && newline + 1 < kept.len()
            {
                return kept[newline + 1..].to_owned();
            }
            return kept.to_owned();
        }
        start = index;
    }
    text.to_owned()
}

fn bounded_log_text(bytes: &[u8], truncated: &mut bool) -> String {
    let text = String::from_utf8_lossy(bytes);
    // JSON escaping and invalid UTF-8 replacement must not overflow the node frame.
    let mut retained = String::new();
    let mut encoded_bytes = 2;
    for character in text.chars() {
        let cost = match character {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            c if c <= '\u{1f}' => 6,
            c => c.len_utf8(),
        };
        if encoded_bytes + cost > 16 * 1024 + 2 {
            *truncated = true;
            break;
        }
        retained.push(character);
        encoded_bytes += cost;
    }
    retained
}

pub fn info(candidate: &Candidate) -> Result<EngineInfo, CandidateError> {
    Observer::connect(candidate)?.info()
}

fn read_probe_status(
    transport: &Transport,
    id: &str,
    verify: impl Fn() -> Result<(), CandidateError>,
) -> Result<Option<String>, CandidateError> {
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(failure("Invalid probe container identity."));
    }
    verify()?;
    let bytes = match transport.request_bytes(
        Method::GET,
        &format!("/v1.53/containers/{id}/archive?path=/run/hack-http-probe-state/status"),
        None,
    ) {
        Ok(bytes) => bytes,
        Err(e) if e.code == "engine_not_found" => {
            verify()?;
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    if bytes.len() > 32_768 {
        return Err(failure("Probe archive exceeds its budget."));
    }
    let mut archive = tar::Archive::new(bytes.as_slice());
    let mut entries = archive
        .entries()
        .map_err(|_| failure("Invalid probe archive."))?;
    let mut entry = entries
        .next()
        .ok_or_else(|| failure("Empty probe archive."))?
        .map_err(|_| failure("Invalid probe archive."))?;
    if entry
        .path()
        .map_err(|_| failure("Invalid probe path."))?
        .as_ref()
        != Path::new("status")
        || !entry.header().entry_type().is_file()
        || entry.size() > 256
    {
        return Err(failure("Unexpected probe archive entry."));
    }
    let mut raw = String::new();
    entry
        .read_to_string(&mut raw)
        .map_err(|_| failure("Invalid probe status."))?;
    drop(entry);
    if entries.next().is_some() {
        return Err(failure("Multiple probe archive entries."));
    }
    verify()?;
    Ok(Some(raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::net::UnixListener;

    #[test]
    fn containers_must_name_their_network_and_never_join_the_build_bridge() {
        let create = |mode: Value| {
            require_owned_network(
                &Method::POST,
                "/v1.53/containers/create?name=x",
                Some(&serde_json::json!({"HostConfig": {"NetworkMode": mode}})),
            )
        };
        for refused in [
            Value::Null,
            serde_json::json!(""),
            serde_json::json!("default"),
            serde_json::json!("bridge"),
            serde_json::json!("host"),
            serde_json::json!(7),
        ] {
            assert_eq!(create(refused).unwrap_err().code, "engine_network_refused");
        }
        for allowed in ["none", "hack-local-owned", "container:abc"] {
            assert!(create(serde_json::json!(allowed)).is_ok());
        }
        assert!(require_owned_network(&Method::POST, "/v1.53/containers/create", None).is_err());
        assert!(
            require_owned_network(&Method::POST, "/v1.53/networks/bridge/connect", None).is_err()
        );
        assert!(
            require_owned_network(&Method::POST, "/v1.53/networks/owned/connect", None).is_ok()
        );
        assert!(require_owned_network(&Method::GET, "/v1.53/networks/bridge", None).is_ok());
    }

    #[test]
    fn explicit_request_budget_never_extends_mutation_admission() {
        let now = Instant::now();
        let early = now + Duration::from_secs(1);
        let late = now + Duration::from_secs(20);
        let default = Duration::from_secs(40);
        assert!(
            request_timeout(default, Some(early), Some(late)).unwrap() <= Duration::from_secs(1)
        );
        assert!(
            request_timeout(default, Some(late), Some(early)).unwrap() <= Duration::from_secs(1)
        );
        assert_eq!(request_timeout(default, None, None).unwrap(), default);
        assert!(request_timeout(default, Some(now), Some(late)).is_err());
        assert!(request_timeout(default, Some(late), Some(now)).is_err());
        // GET/HEAD/DELETE omit admission but still honor an explicit cleanup budget.
        assert!(request_timeout(default, None, Some(late)).unwrap() > Duration::from_secs(1));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bounded_acquisition_cancellation_and_expiry_do_not_initialize_state() {
        use std::os::unix::fs::DirBuilderExt;
        let path = std::env::temp_dir().join(format!(
            "hack-engine-acquire-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            crate::next_test_scratch()
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        let candidate = Candidate::discover(&path).unwrap();
        let cancelled = Engine::connect_until(
            &candidate,
            std::time::Instant::now() + Duration::from_secs(1),
            || true,
        );
        assert_eq!(
            cancelled.err().unwrap().code,
            "provider_acquisition_cancelled"
        );
        let expired = Engine::connect_until(&candidate, std::time::Instant::now(), || false);
        assert_eq!(expired.err().unwrap().code, "provider_busy");
        assert!(!candidate.state_root.exists());
        std::fs::remove_dir(path).unwrap();
    }

    #[test]
    fn logs_preserve_streams_bound_output_and_reject_partial_frames() {
        let frame = |stream: u8, payload: &[u8]| {
            let mut bytes = vec![stream, 0, 0, 0];
            bytes.extend((payload.len() as u32).to_be_bytes());
            bytes.extend(payload);
            bytes
        };
        let mut bytes = frame(1, b"hello");
        bytes.extend(frame(2, b"failure"));
        assert_eq!(
            decode_logs(&bytes).unwrap(),
            ("hello".into(), "failure".into(), false)
        );
        assert!(decode_logs(&bytes[..bytes.len() - 1]).is_err());
        assert!(decode_logs(&[1, 0, 0]).is_err());
        assert!(decode_logs(&[3, 0, 0, 0, 0, 0, 0, 0]).is_err());
        let (stdout, stderr, truncated) = decode_logs(&frame(1, &vec![b'x'; 20000])).unwrap();
        assert_eq!(stdout.len(), 16384);
        assert!(stderr.is_empty() && truncated);
        let (stdout, _, truncated) = decode_logs(&frame(1, &vec![0; 16000])).unwrap();
        assert!(truncated);
        assert!(serde_json::to_vec(&stdout).unwrap().len() <= 16386);
    }

    #[test]
    fn finite_logs_with_escaped_text_fit_the_runtime_control_frame() {
        // A snapshot includes the ordered lines and a second copy split by stream.
        // Escaped control characters expand up to sixfold in the JSON reply.
        for byte in [0, b'"', b'\\', b'x'] {
            let payload = vec![byte; 64 * 1024];
            let mut frame = vec![2, 0, 0, 0];
            frame.extend((payload.len() as u32).to_be_bytes());
            frame.extend(payload);
            let tail = decode_log_lines(&frame).unwrap();
            assert!(tail.truncated);
            let (stdout, stderr) = tail.split();
            let result = crate::provider::graph::ServiceLogResult {
                container: "a".repeat(64),
                stdout,
                stderr,
                lines: tail.lines,
                truncated: tail.truncated,
            };
            let response = serde_json::json!({
                "v": 1, "id": "x".repeat(64), "ok": true,
                "result": { "ok": true, "value": result }
            });
            let length = serde_json::to_vec(&response).unwrap().len();
            assert!(length <= crate::service::CONTROL_FRAME_LIMIT, "{length}");
        }
    }

    #[test]
    fn log_tails_interleave_by_engine_order_and_keep_whole_newest_lines() {
        let frame = |stream: u8, payload: &[u8]| {
            let mut bytes = vec![stream, 0, 0, 0];
            bytes.extend((payload.len() as u32).to_be_bytes());
            bytes.extend(payload);
            bytes
        };
        let line = |stream, text: &str| LogLine {
            stream,
            text: text.into(),
        };
        // Engine order interleaves streams; a line split across frames stays whole.
        let mut bytes = frame(1, b"one\n");
        bytes.extend(frame(2, b"warn\n"));
        bytes.extend(frame(1, b"tw"));
        bytes.extend(frame(2, b"err\n"));
        bytes.extend(frame(1, b"o\nlast"));
        let tail = decode_log_lines(&bytes).unwrap();
        assert_eq!(
            tail.lines,
            vec![
                line(LogStream::Stdout, "one\n"),
                line(LogStream::Stderr, "warn\n"),
                line(LogStream::Stdout, "two\n"),
                line(LogStream::Stderr, "err\n"),
                line(LogStream::Stdout, "last"),
            ]
        );
        assert!(!tail.truncated);
        assert_eq!(
            tail.split(),
            ("one\ntwo\nlast".into(), "warn\nerr\n".into())
        );
        assert!(decode_log_lines(&bytes[..bytes.len() - 1]).is_err());
        assert!(decode_log_lines(&[3, 0, 0, 0, 0, 0, 0, 0]).is_err());

        // Over budget: the oldest whole lines are dropped, newest kept, never cut.
        let mut bytes = Vec::new();
        for index in 0..2000 {
            let stream = if index % 3 == 0 { 2 } else { 1 };
            bytes.extend(frame(stream, format!("line {index:04} \"x\"\n").as_bytes()));
        }
        let tail = decode_log_lines(&bytes).unwrap();
        assert!(tail.truncated);
        assert_eq!(tail.lines.last().unwrap().text, "line 1999 \"x\"\n");
        assert!(tail.lines.len() < 2000);
        assert!(
            tail.lines
                .iter()
                .all(|line| { line.text.starts_with("line ") && line.text.ends_with("\"x\"\n") })
        );
        let first: usize = tail.lines[0].text[5..9].parse().unwrap();
        assert_eq!(first + tail.lines.len(), 2000);
        let encoded = serde_json::to_vec(&tail.lines).unwrap().len();
        assert!(encoded <= LOG_TAIL_BUDGET, "{encoded}");

        // Only a single line larger than the whole budget is cut, and that is explicit.
        let tail = decode_log_lines(&frame(1, &vec![b'y'; 100_000])).unwrap();
        assert!(tail.truncated);
        assert_eq!(tail.lines.len(), 1);
        assert!(serde_json::to_vec(&tail.lines).unwrap().len() <= LOG_TAIL_BUDGET);
        let tail = decode_log_lines(&frame(2, &vec![0; 20_000])).unwrap();
        assert!(tail.truncated);
        assert!(serde_json::to_vec(&tail.lines).unwrap().len() <= LOG_TAIL_BUDGET);
    }

    #[test]
    fn per_stream_tails_stay_within_the_authored_logs_stream_bound() {
        let frame = |stream: u8, payload: &[u8]| {
            let mut bytes = vec![stream, 0, 0, 0];
            bytes.extend((payload.len() as u32).to_be_bytes());
            bytes.extend(payload);
            bytes
        };
        let encoded = |text: &str| serde_json::to_vec(text).unwrap().len();
        // One 20,000-byte stdout line interleaved with stderr fits the combined tail
        // but not one stream: it keeps its most recent bytes, exactly at the bound.
        let mut line = vec![b'x'; 20_000];
        line.push(b'\n');
        let mut bytes = frame(2, b"warn one\n");
        bytes.extend(frame(1, &line[..7_000]));
        bytes.extend(frame(2, b"warn two\n"));
        bytes.extend(frame(1, &line[7_000..]));
        assert!(!decode_log_lines(&bytes).unwrap().truncated);
        let (stdout, stderr, truncated) = stream_tail(&bytes).unwrap();
        assert!(truncated);
        assert_eq!(stdout, format!("{}\n", "x".repeat(16_382)));
        assert_eq!(encoded(&stdout), LOG_STREAM_BUDGET);
        assert_eq!(stderr, "warn one\nwarn two\n");

        // A newer whole line follows: the older line that no longer fits is dropped.
        bytes.extend(frame(1, b"done\n"));
        let (stdout, stderr, truncated) = stream_tail(&bytes).unwrap();
        assert!(truncated);
        assert_eq!(
            (stdout.as_str(), stderr.as_str()),
            ("done\n", "warn one\nwarn two\n")
        );

        // Escaping and multi-byte text are budgeted as encoded JSON on char boundaries.
        let mut text = "é".repeat(5_000).into_bytes();
        text.extend(vec![0; 2_000]);
        text.extend("ü".repeat(5_000).into_bytes());
        let (stdout, _, truncated) = stream_tail(&frame(1, &text)).unwrap();
        assert!(truncated && stdout.ends_with('ü'));
        assert!(
            encoded(&stdout) <= LOG_STREAM_BUDGET,
            "{}",
            encoded(&stdout)
        );

        // Within the bound, both streams are unchanged and not marked truncated.
        let mut bytes = frame(1, b"one\n");
        bytes.extend(frame(2, b"err\n"));
        bytes.extend(frame(1, b"two"));
        assert_eq!(
            stream_tail(&bytes).unwrap(),
            ("one\ntwo".into(), "err\n".into(), false)
        );
    }

    #[test]
    fn rejection_classification_never_returns_response_values() {
        assert_eq!(
            rejection_category(br#"{"message":"permission denied at /secret/DO_NOT_RETURN"}"#),
            "permission-denied"
        );
        assert_eq!(rejection_category(b"DO_NOT_RETURN"), "unclassified");
        assert_eq!(
            rejection_category(
                br#"{"message":"symlink /secret/DO_NOT_RETURN: no space left on device"}"#
            ),
            "storage-exhausted"
        );
    }

    fn exchange(response: &'static [u8]) -> Result<Value, CandidateError> {
        let path = crate::socket_test_parent().join(format!(
            "hc-{}-{}.sock",
            std::process::id(),
            crate::node::now()
        ));
        let listener = UnixListener::bind(&path).unwrap();
        let worker = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut data = [0_u8; 4096];
            let n = socket.read(&mut data).unwrap();
            assert!(
                std::str::from_utf8(&data[..n])
                    .unwrap()
                    .starts_with("GET /version HTTP/1.1\r\n")
            );
            socket.write_all(response).unwrap();
        });
        let result = Transport::new(&path, Duration::from_millis(500))
            .unwrap()
            .request(Method::GET, "/version", None);
        worker.join().unwrap();
        std::fs::remove_file(path).unwrap();
        result
    }

    #[test]
    fn unix_engine_transport_decodes_chunked_json_and_refuses_redirects() {
        assert_eq!(
            exchange(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"x\":1}\r\n0\r\n\r\n"
            )
            .unwrap(),
            serde_json::json!({"x":1})
        );
        assert_eq!(exchange(b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/secret\r\nContent-Length: 0\r\n\r\n").unwrap_err().code, "engine_rejected");
        let error = exchange(b"HTTP/1.1 500 Internal Server Error\r\nConnection: close\r\n\r\n{\"message\":\"failed to create shim task: ttrpc: closed /secret/DO_NOT_RETURN\"}").unwrap_err();
        assert_eq!(error.code, "engine_rejected");
        assert_eq!(
            error.message,
            "Private engine returned HTTP 500 (runtime-channel-closed). Response values are omitted."
        );
        assert!(exchange(b"HTTP/1.1 200 OK\r\nContent-Length: 4194305\r\n\r\n").is_err());
        assert!(exchange(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\n{\"x\":").is_err());
    }

    #[test]
    fn engine_cache_hits_on_same_identity_and_evicts_on_boot_incarnation_or_transport_error() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let path = std::env::temp_dir().join(format!(
            "hc-cache-{}-{}.sock",
            std::process::id(),
            crate::node::now()
        ));
        let listener = UnixListener::bind(&path).unwrap();
        let version_hits = Arc::new(AtomicUsize::new(0));
        let drop_next = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));

        let hits_clone = Arc::clone(&version_hits);
        let drop_clone = Arc::clone(&drop_next);
        let stop_clone = Arc::clone(&stop);
        let version_body = serde_json::json!({
            "Version": artifact::ENGINE_VERSION,
            "ApiVersion": "1.53",
            "Os": "linux",
            "Arch": "arm64",
        })
        .to_string();

        let server = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let mut workers = Vec::new();
            while !stop_clone.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        let hits = Arc::clone(&hits_clone);
                        let drop_flag = Arc::clone(&drop_clone);
                        let stop_flag = Arc::clone(&stop_clone);
                        let body = version_body.clone();
                        workers.push(std::thread::spawn(move || {
                            let _ = socket.set_nonblocking(false);
                            let _ = socket.set_read_timeout(Some(Duration::from_millis(50)));
                            let mut buf = [0_u8; 4096];
                            while !stop_flag.load(Ordering::Relaxed) {
                                match socket.read(&mut buf) {
                                    Ok(0) => break,
                                    Ok(n) => {
                                        if drop_flag.swap(false, Ordering::SeqCst) {
                                            break;
                                        }
                                        let req = std::str::from_utf8(&buf[..n]).unwrap_or("");
                                        if req.starts_with("GET /version ") {
                                            hits.fetch_add(1, Ordering::SeqCst);
                                            let resp = format!(
                                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                                                body.len(),
                                                body
                                            );
                                            if socket.write_all(resp.as_bytes()).is_err() {
                                                break;
                                            }
                                        } else if req.starts_with("GET /ping ") {
                                            let resp =
                                                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
                                            if socket.write_all(resp).is_err() {
                                                break;
                                            }
                                        } else {
                                            break;
                                        }
                                    }
                                    Err(err)
                                        if err.kind() == std::io::ErrorKind::WouldBlock
                                            || err.kind() == std::io::ErrorKind::TimedOut => {}
                                    Err(_) => break,
                                }
                            }
                        }));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            for worker in workers {
                let _ = worker.join();
            }
        });

        let fetch_info = |key: &EngineCacheKey| -> Result<EngineInfo, CandidateError> {
            let transport = Transport::cached(key.clone(), Duration::from_millis(500))?;
            if let Some(info) = cached_engine_info(transport.cache_key.as_ref()) {
                return Ok(info);
            }
            let info = decode_info(transport.request(Method::GET, "/version", None)?)?;
            store_engine_info(transport.cache_key.as_ref(), &info);
            Ok(info)
        };

        let key1 = EngineCacheKey::for_socket(path.clone(), "boot-a".into(), "inc-1".into())
            .expect("socket key");
        let info1 = fetch_info(&key1).unwrap();
        assert_eq!(info1.version, artifact::ENGINE_VERSION);
        assert_eq!(version_hits.load(Ordering::SeqCst), 1);

        // Second connect with identical key skips GET /version.
        let info2 = fetch_info(&key1).unwrap();
        assert_eq!(info2, info1);
        assert_eq!(version_hits.load(Ordering::SeqCst), 1);

        // Changing boot_id misses cache and re-fetches /version.
        let key_boot = EngineCacheKey::for_socket(path.clone(), "boot-b".into(), "inc-1".into())
            .expect("socket key");
        assert_eq!(fetch_info(&key_boot).unwrap(), info1);
        assert_eq!(version_hits.load(Ordering::SeqCst), 2);

        // Changing incarnation misses cache and re-fetches /version.
        let key_inc = EngineCacheKey::for_socket(path.clone(), "boot-a".into(), "inc-2".into())
            .expect("socket key");
        assert_eq!(fetch_info(&key_inc).unwrap(), info1);
        assert_eq!(version_hits.load(Ordering::SeqCst), 3);

        // Transport error immediately evicts the cached entry so the next connect re-fetches /version.
        drop_next.store(true, Ordering::SeqCst);
        let transport = Transport::cached(key1.clone(), Duration::from_millis(500)).unwrap();
        assert!(transport.request(Method::GET, "/ping", None).is_err());
        assert!(cached_engine_info(Some(&key1)).is_none());
        assert_eq!(fetch_info(&key1).unwrap(), info1);
        assert_eq!(version_hits.load(Ordering::SeqCst), 4);

        // Same-boot socket replacement at the identical path with identical boot_id and
        // incarnation invalidates the cached /version observation (both for stale keys
        // and fresh connects) and rejects a mismatched replacement version.
        let replacement_path = path.with_extension("s2");
        let _ = std::fs::remove_file(&replacement_path);
        let replacement_listener = UnixListener::bind(&replacement_path).unwrap();
        std::fs::rename(&replacement_path, &path).unwrap();
        let stop_rep = Arc::new(AtomicBool::new(false));
        let stop_rep_clone = Arc::clone(&stop_rep);
        let rep_hits = Arc::new(AtomicUsize::new(0));
        let rep_hits_clone = Arc::clone(&rep_hits);
        let bad_version_body = serde_json::json!({
            "Version": "99.99.99-unpinned",
            "ApiVersion": "1.53",
            "Os": "linux",
            "Arch": "arm64",
        })
        .to_string();
        let rep_server = std::thread::spawn(move || {
            replacement_listener.set_nonblocking(true).unwrap();
            let mut workers = Vec::new();
            while !stop_rep_clone.load(Ordering::Relaxed) {
                match replacement_listener.accept() {
                    Ok((mut socket, _)) => {
                        let hits = Arc::clone(&rep_hits_clone);
                        let body = bad_version_body.clone();
                        workers.push(std::thread::spawn(move || {
                            let _ = socket.set_nonblocking(false);
                            let _ = socket.set_read_timeout(Some(Duration::from_millis(100)));
                            let mut buf = [0_u8; 4096];
                            if let Ok(n) = socket.read(&mut buf)
                                && n > 0
                                && std::str::from_utf8(&buf[..n])
                                    .unwrap_or("")
                                    .starts_with("GET /version ")
                            {
                                hits.fetch_add(1, Ordering::SeqCst);
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                                    body.len(),
                                    body
                                );
                                let _ = socket.write_all(resp.as_bytes());
                            }
                        }));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            for worker in workers {
                let _ = worker.join();
            }
        });
        assert!(cached_engine_info(Some(&key1)).is_none());
        let replaced_key =
            EngineCacheKey::for_socket(path.clone(), "boot-a".into(), "inc-1".into())
                .expect("replaced socket key");
        assert_ne!(replaced_key.socket_ino, key1.socket_ino);
        let err = fetch_info(&replaced_key).unwrap_err();
        assert_eq!(err.code, "engine_protocol");
        assert_eq!(rep_hits.load(Ordering::SeqCst), 1);

        // Bounded capacity: inserting more than ENGINE_CACHE_CAPACITY keys never exceeds the cap.
        for i in 0..(ENGINE_CACHE_CAPACITY + 4) {
            let k =
                EngineCacheKey::for_socket(path.clone(), format!("boot-cap-{i}"), "inc-cap".into())
                    .expect("cap socket key");
            let _ = Transport::cached(k, Duration::from_millis(500)).unwrap();
        }
        assert!(
            engine_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entries
                .len()
                <= ENGINE_CACHE_CAPACITY
        );

        stop_rep.store(true, Ordering::SeqCst);
        rep_server.join().unwrap();
        stop.store(true, Ordering::SeqCst);
        server.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn transient_connect_refusal_retries_pre_send_and_bounds_dead_socket() {
        let suffix = format!("{}-{}", std::process::id(), crate::node::now());
        let dead_path = std::env::temp_dir().join(format!("hc-dead-{suffix}.sock"));
        let _ = std::fs::remove_file(&dead_path);
        drop(UnixListener::bind(&dead_path).unwrap());

        let dead_transport = Transport::new(&dead_path, Duration::from_secs(2)).unwrap();
        let (err, pre_send) = dead_transport
            .request_bytes_until_classified(Method::GET, "/_ping", None, None)
            .expect_err("permanently refused socket must fail after bounded retries");
        assert!(pre_send, "connect refusal must remain classified pre-send");
        assert_eq!(err.code, "engine_protocol");
        assert!(err.message.contains("no request was sent"));
        let _ = std::fs::remove_file(&dead_path);

        let transient_path = std::env::temp_dir().join(format!("hc-retry-{suffix}.sock"));
        let replacement_path = std::env::temp_dir().join(format!("hc-retry-rep-{suffix}.sock"));
        let _ = std::fs::remove_file(&transient_path);
        let _ = std::fs::remove_file(&replacement_path);
        // Bind and drop so connect(2) returns ECONNREFUSED until the atomic rename swaps in
        // a live listener with no ENOENT window.
        drop(UnixListener::bind(&transient_path).unwrap());

        let transient_for_thread = transient_path.clone();
        let replacement_for_thread = replacement_path.clone();
        let server = std::thread::spawn(move || {
            let listener = UnixListener::bind(&replacement_for_thread).unwrap();
            std::thread::sleep(Duration::from_millis(20));
            std::fs::rename(&replacement_for_thread, &transient_for_thread).unwrap();
            let (mut socket, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 4096];
            let _ = socket.read(&mut buf);
            let body = "OK";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(resp.as_bytes());
        });

        let transport = Transport::new(&transient_path, Duration::from_secs(2)).unwrap();
        let bytes = transport
            .request_bytes_until(Method::GET, "/_ping", None, None)
            .expect("transient ECONNREFUSED must recover within pre-send backoff");
        assert_eq!(bytes, b"OK");
        server.join().unwrap();
        let _ = std::fs::remove_file(&transient_path);
        let _ = std::fs::remove_file(&replacement_path);
    }

    #[test]
    fn cached_read_pool_reuses_get_connections_evicts_closed_idle_and_isolates_mutations() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };

        let suffix = format!("{}-{}", std::process::id(), crate::node::now());
        let sock_path = std::env::temp_dir().join(format!("hc-keepalive-{suffix}.sock"));
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_for_thread = Arc::clone(&accepts);
        let conn1_closed = Arc::new(AtomicBool::new(false));
        let conn1_closed_for_thread = Arc::clone(&conn1_closed);

        // Connection 1: serves 3 keep-alive GET requests then closes after the 3rd reply.
        // Connection 2: serves 1 GET request after hyper's pool discards closed conn 1.
        // Connection 3: receives 1 POST request and closes without replying -> must fail closed, zero retry.
        let server = std::thread::spawn(move || {
            let write_ok = |socket: &mut std::os::unix::net::UnixStream, close: bool| {
                let body = "OK";
                let conn = if close { "close" } else { "keep-alive" };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: {conn}\r\n\r\n{}",
                    body.len(),
                    body
                );
                socket.write_all(resp.as_bytes()).unwrap();
            };

            // Conn 1: serve 3 GETs over one keep-alive connection, then drop cleanly.
            let (mut s1, _) = listener.accept().unwrap();
            accepts_for_thread.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0_u8; 4096];
            for _ in 0..3 {
                let n = s1.read(&mut buf).unwrap();
                assert!(n > 0);
                write_ok(&mut s1, false);
            }
            drop(s1);
            conn1_closed_for_thread.store(true, Ordering::SeqCst);

            // Conn 2: fresh GET after conn 1 EOF was observed by hyper's pool.
            let (mut s2, _) = listener.accept().unwrap();
            accepts_for_thread.fetch_add(1, Ordering::SeqCst);
            let n = s2.read(&mut buf).unwrap();
            assert!(n > 0);
            write_ok(&mut s2, true);
            drop(s2);

            // Conn 3: POST request -> read request and drop without replying.
            let (mut s3, _) = listener.accept().unwrap();
            accepts_for_thread.fetch_add(1, Ordering::SeqCst);
            let n = s3.read(&mut buf).unwrap();
            assert!(n > 0);
            drop(s3);
        });

        let key = EngineCacheKey::for_socket(sock_path.clone(), "boot-ka".into(), "inc-ka".into())
            .expect("keepalive socket key");
        let transport = Transport::cached(key.clone(), Duration::from_secs(2)).unwrap();

        // 3 sequential GETs reuse 1 connection.
        for _ in 0..3 {
            let bytes = transport
                .request_bytes(Method::GET, "/_ping", None)
                .unwrap();
            assert_eq!(bytes, b"OK");
        }
        assert_eq!(accepts.load(Ordering::SeqCst), 1);

        // Wait until the server thread has closed conn 1, then poll until hyper's
        // background task observes EOF and opens fresh conn 2 without a fixed sleep.
        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while !conn1_closed.load(Ordering::SeqCst) && Instant::now() < wait_deadline {
            std::thread::yield_now();
        }
        assert!(conn1_closed.load(Ordering::SeqCst));
        let mut bytes = None;
        while Instant::now() < wait_deadline {
            match transport.request_bytes(Method::GET, "/_ping", None) {
                Ok(reply) => {
                    bytes = Some(reply);
                    break;
                }
                Err(_) if accepts.load(Ordering::SeqCst) == 1 => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(err) => panic!("unexpected 4th GET error: {err:?}"),
            }
        }
        assert_eq!(bytes.expect("4th GET must succeed on conn 2"), b"OK");
        assert_eq!(accepts.load(Ordering::SeqCst), 2);

        // Mutation (POST) uses fresh non-pooled conn 3 and must fail closed without retrying.
        let (err, pre_send) = transport
            .request_bytes_until_classified(Method::POST, "/v1.53/images/prune", None, None)
            .expect_err("dropped POST must fail closed as uncertain");
        assert!(!pre_send);
        assert_eq!(err.code, "engine_protocol");
        assert_eq!(accepts.load(Ordering::SeqCst), 3);

        evict_engine_cache(Some(&key));
        server.join().unwrap();
        let _ = std::fs::remove_file(&sock_path);
    }
}

#[cfg(all(test, feature = "environment-launcher"))]
mod admission_tests;
