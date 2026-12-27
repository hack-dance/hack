//! Foreground private routing authority; its owner must retain a pipe on stdin.
pub(in crate::provider) mod aliases;
pub mod certificates;
mod exit_watch;
mod index;
pub mod managed;
pub mod ownership;
use super::{publication, state};
use crate::{Candidate, CandidateError};
use std::{
    fs,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::Path,
    time::{Duration, Instant},
};
const LIMIT: usize = 4096;
const CLIENTS: usize = 32;
/// Maximum time allowed for an in-flight request read or response flush.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(1);
/// Maximum idle lifetime for an open HTTP/1.1 keep-alive connection between requests.
const KEEP_ALIVE_IDLE: Duration = Duration::from_secs(15);
/// Test bound for how soon the serving loop notices a closed owner FIFO
/// (HACK-2720). Production waits event-driven with zero idle wakeups via
/// [`OwnerWatch`].
#[cfg(test)]
const OWNER_CHECK_MS: i32 = 1000;
/// Bounds on asking the owner's Caddy to stop through its admin socket.
const CADDY_STOP_IO: Duration = Duration::from_secs(1);
const CADDY_STOP_WAIT: Duration = Duration::from_secs(2);
fn error() -> CandidateError {
    CandidateError::new(
        "hostname_authority",
        "Private authority transport refused; preserve unknown resources.",
    )
}
struct Client {
    stream: UnixStream,
    request: Vec<u8>,
    response: Option<Vec<u8>>,
    sent: usize,
    keep_alive: bool,
    idle: bool,
    deadline: Instant,
}
fn response(code: u16, body: &[u8], endpoint: Option<&str>, keep_alive: bool) -> Vec<u8> {
    let status = match code {
        200 => "OK",
        403 => "Forbidden",
        503 => "Service Unavailable",
        _ => "Bad Request",
    };
    let connection = if keep_alive { "keep-alive" } else { "close" };
    let mut out = format!(
        "HTTP/1.1 {code} {status}\r\nConnection: {connection}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(endpoint) = endpoint {
        out.push_str(&format!("X-Hack-Endpoint: {endpoint}\r\n"));
    }
    out.push_str("\r\n");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}
struct ParsedRequest {
    target: String,
    route: bool,
    keep_alive: bool,
}
#[cfg(test)]
fn parse(bytes: &[u8]) -> Result<(String, bool), ()> {
    parse_request_full(bytes, RequestMode::Read).map(|req| (req.target, req.route))
}
#[derive(PartialEq, Eq)]
enum RequestMode {
    Read,
    Stop,
    Certificate,
}
struct Head<'a> {
    path: &'a str,
    headers: std::collections::BTreeMap<String, &'a str>,
    keep_alive: bool,
}

fn head<'a>(bytes: &'a [u8], mode: &RequestMode) -> Result<Head<'a>, ()> {
    let text = std::str::from_utf8(bytes).map_err(|_| ())?;
    if !text.is_ascii() || !text.ends_with("\r\n\r\n") {
        return Err(());
    }
    let mut lines = text[..text.len() - 4].split("\r\n");
    let first = lines.next().ok_or(())?.split(' ').collect::<Vec<_>>();
    if first.len() != 3
        || first[0]
            != if *mode == RequestMode::Stop {
                "POST"
            } else {
                "GET"
            }
        || first[2] != "HTTP/1.1"
    {
        return Err(());
    }
    let mut headers = std::collections::BTreeMap::new();
    for (index, line) in lines.enumerate() {
        let (key, value) = line.split_once(':').ok_or(())?;
        if index >= 64
            || key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || value.bytes().any(|b| b < 32 && b != b'\t')
            || value.contains('\x7f')
        {
            return Err(());
        }
        if headers
            .insert(key.to_ascii_lowercase(), value.trim())
            .is_some()
        {
            return Err(());
        }
    }
    if !headers.contains_key("host")
        || headers.contains_key("transfer-encoding")
        || headers.get("content-length").is_some_and(|n| *n != "0")
    {
        return Err(());
    }
    let keep_alive = !headers.get("connection").is_some_and(|val| {
        val.split(',')
            .any(|token| token.trim().eq_ignore_ascii_case("close"))
    });
    Ok(Head {
        path: first[1],
        headers,
        keep_alive,
    })
}

fn parse_request_full(bytes: &[u8], mode: RequestMode) -> Result<ParsedRequest, ()> {
    let Head {
        path,
        headers,
        keep_alive,
    } = head(bytes, &mode)?;
    if mode == RequestMode::Stop {
        let hash = path.strip_prefix("/stop?identity=").ok_or(())?;
        if hash.len() != 64
            || !hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(());
        }
        return Ok(ParsedRequest {
            target: hash.into(),
            route: false,
            keep_alive: false,
        });
    }
    if mode == RequestMode::Certificate {
        let name = path.strip_prefix("/ask?domain=").ok_or(())?;
        return Ok(ParsedRequest {
            target: publication::normalize_hostname(name).map_err(|_| ())?,
            route: false,
            keep_alive,
        });
    }
    let (name, route) = if path == "/route" {
        let authority = headers.get("host").ok_or(())?;
        if headers.get("x-forwarded-host") != Some(authority) {
            return Err(());
        }
        let name = if let Some((name, port)) = authority.split_once(':') {
            if port.is_empty()
                || !port.bytes().all(|b| b.is_ascii_digit())
                || !port.parse::<u16>().is_ok_and(|p| p != 0)
            {
                return Err(());
            }
            name
        } else {
            authority
        };
        (name, true)
    } else if let Some(name) = path.strip_prefix("/lookup?hostname=") {
        (name, false)
    } else {
        return Err(());
    };
    let target = publication::normalize_hostname(name).map_err(|_| ())?;
    if target == "localhost" {
        return Err(());
    }
    Ok(ParsedRequest {
        target,
        route,
        keep_alive,
    })
}
fn local_routes(candidate: &Candidate, direct: bool) -> Result<aliases::Aliases, CandidateError> {
    if direct {
        super::direct_project::routes::local_routes(candidate)
    } else {
        publication::local_routes(candidate)
    }
}

/// Bind a potential browser fallback to this exact run. This check alone
/// does not prove that the listener, application or certificate is ready.
pub fn owns_alias(
    candidate: &Candidate,
    direct: bool,
    name: &str,
    service: &str,
    run: &str,
) -> bool {
    local_routes(candidate, direct).is_ok_and(|routes| {
        routes
            .source(name)
            .is_some_and(|source| source.service == service && source.run == run)
    })
}

fn answer(
    candidate: &Candidate,
    bytes: &[u8],
    budget: &mut Option<certificates::Budget>,
    cache: &mut publication::PublicationLookupCache,
) -> (Vec<u8>, bool) {
    let direct = budget.as_ref().is_some_and(|b| b.direct(candidate));
    let managed = budget.is_some();
    let mut published = |host: &str| {
        if direct {
            super::direct_project::routes::lookup(candidate, host)
        } else {
            publication::lookup_hostname_cached(candidate, host, cache)
        }
    };
    if managed && bytes.starts_with(b"GET /projects ") {
        let Some(port) = index::port(bytes) else {
            return (response(403, b"{}", None, false), false);
        };
        // This is a single-threaded authority. Bound discovery work so a
        // large registry cannot monopolize ordinary routing requests.
        let deadline = Instant::now() + REQUEST_TIMEOUT / 2;
        let page = local_routes(candidate, direct).ok().and_then(|routes| {
            let page = index::page(port, routes.names(), |name| {
                (Instant::now() < deadline).then(|| match routes.source(name) {
                    Some(source) => published(&source.host).is_ok_and(|v| v["run"] == source.run),
                    None => published(name).is_ok(),
                })
            })?;
            (routes == local_routes(candidate, direct).ok()?).then_some(page)
        });
        return (
            page.unwrap_or_else(|| response(503, b"{}", None, false)),
            false,
        );
    }
    // Resolve the optional name through its actual publication and check
    // the mapping again after the socket and process observations.
    let mut lookup = |name: &str| {
        if managed
            && name.ends_with(".localhost")
            && let Some(source) = local_routes(candidate, direct)?.source(name)
        {
            let mut found = published(&source.host)?;
            if found["run"] != source.run
                || local_routes(candidate, direct)?.source(name) != Some(source)
            {
                return Err(error());
            }
            found["hostname"] = name.into();
            return Ok(found);
        }
        published(name)
    };
    if let Some(budget) = budget
        && let Ok(req) = parse_request_full(bytes, RequestMode::Certificate)
    {
        let admitted = (|| -> Result<(), CandidateError> {
            // The index belongs to the loopback frontend, never an app.
            // Its certificate consumes the same durable budget as any site.
            if req.target == "localhost" {
                return budget.admit(&req.target);
            }
            let before = lookup(&req.target)?;
            budget.admit(&req.target)?;
            let after = lookup(&req.target)?;
            if before != after {
                return Err(error());
            }
            Ok(())
        })();
        return (
            response(
                if admitted.is_ok() { 200 } else { 403 },
                b"",
                None,
                req.keep_alive,
            ),
            req.keep_alive,
        );
    }

    let Ok(req) = parse_request_full(bytes, RequestMode::Read) else {
        return (response(400, b"{}", None, false), false);
    };
    let found = match lookup(&req.target) {
        Ok(found) => found,
        Err(error) if matches!(error.code, "provider_busy" | "publication_changed") => {
            return (response(503, b"{}", None, req.keep_alive), req.keep_alive);
        }
        Err(_) => return (response(403, b"{}", None, req.keep_alive), req.keep_alive),
    };
    if req.route {
        let Some(endpoint) = found["endpoint"]
            .as_str()
            .filter(|s| s.is_ascii() && !s.bytes().any(|b| b < 32 || b == 127))
        else {
            return (response(403, b"{}", None, req.keep_alive), req.keep_alive);
        };
        (
            response(200, b"", Some(endpoint), req.keep_alive),
            req.keep_alive,
        )
    } else {
        (
            response(
                200,
                &serde_json::to_vec(&found).expect("JSON value"),
                None,
                req.keep_alive,
            ),
            req.keep_alive,
        )
    }
}
/// Use the normal private authority protocol and owner pipe. Direct projects
/// share the host boot and CA without needing a running pool VM.
pub fn serve_direct(
    candidate: &Candidate,
    limit: usize,
    admin: &Path,
) -> Result<(), CandidateError> {
    let (owner, _) = super::direct_project::routes::binding(candidate)?;
    let socket = super::direct_project::routes::authority_socket(candidate)?;
    state::private_directory(socket.parent().ok_or_else(error)?)?;
    let budget = certificates::Budget::open(
        &candidate.state_root.join("direct/certificate-admission"),
        &owner,
        limit,
    )?;
    serve_locked(candidate, &socket, None, Some(budget), 0, Some(admin))
}

/// No background daemon or implicit socket adoption. End of file on the owner
/// pipe revokes this service.
pub fn serve(candidate: &Candidate, socket: &Path) -> Result<(), CandidateError> {
    serve_locked(candidate, socket, None, None, 0, None)
}

/// Whether `path` can name the owner's Caddy admin socket: absolute and short
/// enough for a Unix socket address.
pub(crate) fn caddy_admin_path(path: &Path) -> Result<(), CandidateError> {
    if !path.is_absolute() || path.as_os_str().len() > 100 {
        return Err(error());
    }
    Ok(())
}

/// How long an authority whose owner is gone keeps trying to reach a Caddy
/// that has not bound its admin socket yet (#1271 review, M1).
const CADDY_STOP_PATIENCE: Duration = Duration::from_millis(2000);

/// Why serving ended.
#[derive(Debug, PartialEq, Eq)]
enum ServeEnd {
    /// End of file on the owner pipe: the owner exited or was killed.
    OwnerGone,
    /// A cooperative stop named this authority's receipt.
    Stopped,
}

/// Ask the owner's Caddy to stop through its private admin socket (HACK-2720).
/// Caddy routes every request through this authority (`forward_auth` and the
/// on-demand TLS permission), so it is useless once the authority has gone, and
/// an owner killed outright never stops it: it kept the HTTPS port and answered
/// 403. This is Caddy's own graceful stop (`POST /stop`), never a signal, and only
/// to a socket this user owns, mode 0600, in a private directory: the session
/// directory the owner created for that Caddy. A missing session directory means
/// that Caddy's owner already cleaned up.
///
/// `patience` covers an owner killed after it spawned Caddy but before Caddy
/// bound its admin socket: while the session directory stays and the socket is
/// missing, not yet private, or refuses connections, the attempt is repeated
/// until `patience` runs out. With no patience (a cooperative stop, where the owner itself stops
/// Caddy) one attempt is made. Every step is bounded and the outcome is not
/// trusted: recovery proves the port free separately.
fn stop_caddy(admin: &Path, patience: Duration) {
    let Some(parent) = admin.parent() else {
        return;
    };
    let deadline = Instant::now() + patience;
    let mut stream = loop {
        if state::check_private_directory(parent).is_err() {
            return;
        }
        let attempt = match fs::symlink_metadata(admin) {
            Ok(metadata)
                if !metadata.file_type().is_socket()
                    || metadata.uid() != unsafe { libc::geteuid() } =>
            {
                return;
            }
            // Caddy binds its admin socket and only then sets the `|0600`
            // mode it was given, so a Caddy still starting shows a socket
            // other users could open for a moment (HACK-2743). That is not
            // ready yet: wait like a missing socket, and never connect to it.
            Ok(metadata) if metadata.mode() & 0o077 != 0 => None,
            Ok(_) => UnixStream::connect(admin).ok(),
            Err(_) => None,
        };
        if let Some(stream) = attempt {
            break stream;
        }
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let _ = stream.set_write_timeout(Some(CADDY_STOP_IO));
    let _ = stream.set_read_timeout(Some(CADDY_STOP_IO));
    // Caddy accepts these Host values on a Unix admin socket.
    if stream
        .write_all(b"POST /stop HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return;
    }
    let deadline = Instant::now() + CADDY_STOP_WAIT;
    let mut sink = [0u8; 512];
    while Instant::now() < deadline {
        match stream.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
}

/// `input` is the owner pipe (stdin in production; a test passes its own FIFO).
/// `caddy_admin` is the admin socket of the Caddy that routes through this
/// authority: it is asked to stop whenever serving ends (see [`stop_caddy`]).
fn serve_locked(
    candidate: &Candidate,
    socket: &Path,
    startup_lock: Option<state::Lock>,
    budget: Option<certificates::Budget>,
    input: libc::c_int,
    caddy_admin: Option<&Path>,
) -> Result<(), CandidateError> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(input, stat.as_mut_ptr()) } != 0 {
        return Err(error());
    }
    let stat = unsafe { stat.assume_init() };
    if stat.st_mode & libc::S_IFMT != libc::S_IFIFO {
        return Err(error());
    }
    if !socket.is_absolute() || socket.as_os_str().len() > 100 {
        return Err(error());
    }
    if let Some(admin) = caddy_admin {
        caddy_admin_path(admin)?;
    }
    let parent = socket.parent().ok_or_else(error)?;
    state::check_private_directory(parent)?;
    if !fs::symlink_metadata(parent).map_err(state::io)?.is_dir() {
        return Err(error());
    }
    ownership::Owner::absent(socket)?;
    let listener = UnixListener::bind(socket).map_err(state::io)?;
    let m = fs::symlink_metadata(socket).map_err(state::io)?;
    let mut owned = ownership::Owner::new(socket, &m);
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600)).map_err(state::io)?;
    listener.set_nonblocking(true).map_err(state::io)?;
    let fingerprint = owned.record(candidate)?;
    drop(startup_lock);
    let served = serve_clients(candidate, &listener, &fingerprint, budget, input);
    // Caddy goes with its authority, on every way out of serving; the socket
    // and its receipt go when `owned` drops, after this. Only an owner that is
    // gone may have left a Caddy still starting.
    if let Some(admin) = caddy_admin {
        let patience = if matches!(served, Ok(ServeEnd::OwnerGone)) {
            CADDY_STOP_PATIENCE
        } else {
            Duration::ZERO
        };
        stop_caddy(admin, patience);
    }
    drop(owned);
    served.map(|_| ())
}

/// Drain any stray payload from the owner FIFO and report whether a writer is
/// still open (`true`) or EOF was reached (`false`). Preserves the descriptor's
/// original blocking flags.
#[cfg(not(target_os = "macos"))]
fn drain_owner_pipe(fd: libc::c_int) -> bool {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `stat` is valid writable storage for fstat.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return true;
    }
    // SAFETY: fstat succeeded and initialized `stat`.
    let stat = unsafe { stat.assume_init() };
    if stat.st_mode & libc::S_IFMT != libc::S_IFIFO {
        return true;
    }
    // SAFETY: `fd` is a valid FIFO descriptor; F_GETFL takes no pointer args.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return true;
    }
    let toggled = flags & libc::O_NONBLOCK == 0;
    // SAFETY: `fd` is owned by this process's stdin/test harness; restored below.
    if toggled && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return true;
    }
    let mut open = true;
    let mut buf = [0u8; 256];
    for _ in 0..256 {
        // SAFETY: `buf` is valid writable storage for `buf.len()` bytes.
        let read = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if read == 0 {
            open = false;
            break;
        }
        if read < 0 {
            match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::EINTR) => continue,
                _ => break,
            }
        }
    }
    if toggled {
        // SAFETY: restoring the exact flags observed above.
        unsafe { libc::fcntl(fd, libc::F_SETFL, flags) };
    }
    open
}

#[cfg(any(target_os = "macos", test))]
const OWNER_WATCH_ALIVE: u8 = 0;
#[cfg(any(target_os = "macos", test))]
const OWNER_WATCH_EOF: u8 = 1;

#[cfg(any(target_os = "macos", test))]
type FifoReadFn = Box<dyn FnMut(libc::c_int, &mut [u8]) -> std::io::Result<usize> + Send>;

#[cfg(any(target_os = "macos", test))]
fn raw_fifo_read(fd: libc::c_int, buf: &mut [u8]) -> std::io::Result<usize> {
    // SAFETY: `fd` is owned by the watcher thread and `buf` is valid writable storage.
    let read = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    if read < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(read as usize)
    }
}

/// Blocking-read watcher for Darwin named FIFOs.
///
/// On macOS, neither `poll()` nor `kqueue` (`EVFILT_READ`) notifies on a named
/// FIFO when the last writer closes (HACK-2720), whereas a blocking `read()`
/// returns `0` (EOF) immediately. A dedicated watcher thread blocks in `read()`
/// on a private `F_DUPFD_CLOEXEC` duplicate of `input` (discarding stray
/// payload), retries unexpected read errors instead of treating them as owner
/// death, and sets an explicit [`OWNER_WATCH_EOF`] outcome before signalling
/// the anonymous wake pipe on genuine zero-byte EOF.
#[cfg(any(target_os = "macos", test))]
struct FifoWatch {
    input: libc::c_int,
    wake_read: std::io::PipeReader,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    outcome: std::sync::Arc<std::sync::atomic::AtomicU8>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// Set only if the wake pipe ever closes without recording genuine EOF;
    /// falls back to bounded direct reads so a live owner is never falsely stopped.
    fallback: bool,
}

#[cfg(any(target_os = "macos", test))]
impl FifoWatch {
    #[cfg(target_os = "macos")]
    fn new(input: libc::c_int) -> Result<Self, CandidateError> {
        Self::new_with_reader(input, Box::new(raw_fifo_read))
    }

    fn new_with_reader(
        input: libc::c_int,
        mut read_fn: FifoReadFn,
    ) -> Result<Self, CandidateError> {
        use std::os::fd::{FromRawFd, OwnedFd};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicU8, Ordering},
        };
        // Duplicate the FIFO descriptor so the watcher owns its own fd slot
        // (preventing any use-after-close race if a test closes `input` after
        // a cooperative stop) and cannot leak it across exec.
        // SAFETY: `input` was validated via `fstat` as a FIFO; F_DUPFD_CLOEXEC
        // returns a new independent descriptor or -1 on error.
        let dup_raw = unsafe { libc::fcntl(input, libc::F_DUPFD_CLOEXEC, 0) };
        if dup_raw < 0 {
            return Err(state::io(std::io::Error::last_os_error()));
        }
        // SAFETY: `dup_raw` is a fresh descriptor owned exclusively by `dup_fd`.
        let dup_fd = unsafe { OwnedFd::from_raw_fd(dup_raw) };
        let (wake_read, mut wake_write) = std::io::pipe().map_err(state::io)?;
        let stop = Arc::new(AtomicBool::new(false));
        let outcome = Arc::new(AtomicU8::new(OWNER_WATCH_ALIVE));
        let stop_flag = Arc::clone(&stop);
        let outcome_flag = Arc::clone(&outcome);
        let thread = std::thread::Builder::new()
            .name("hack-owner-fifo-watch".into())
            .spawn(move || {
                let mut buf = [0u8; 256];
                while !stop_flag.load(Ordering::Relaxed) {
                    match read_fn(dup_fd.as_raw_fd(), &mut buf) {
                        Ok(0) => {
                            outcome_flag.store(OWNER_WATCH_EOF, Ordering::Release);
                            let _ = wake_write.write_all(b"x");
                            break;
                        }
                        Ok(_) => continue,
                        Err(err) => match err.raw_os_error() {
                            Some(libc::EINTR) => continue,
                            _ => {
                                // Retry unknown read errors and EAGAIN rather than
                                // signalling EOF: only a zero-byte read proves the
                                // owner closed its write end (HACK-2720).
                                std::thread::sleep(Duration::from_millis(50));
                            }
                        },
                    }
                }
                drop(wake_write);
                drop(dup_fd);
            })
            .map_err(state::io)?;
        Ok(Self {
            input,
            wake_read,
            stop,
            outcome,
            thread: Some(thread),
            fallback: false,
        })
    }

    fn poll_fd(&self) -> libc::c_int {
        if self.fallback {
            -1
        } else {
            self.wake_read.as_raw_fd()
        }
    }

    fn poll_timeout_cap_ms(&self) -> Option<i32> {
        self.fallback.then_some(1000)
    }

    fn handle_event(&mut self, revents: libc::c_short) -> bool {
        use std::sync::atomic::Ordering;
        if self.outcome.load(Ordering::Acquire) == OWNER_WATCH_EOF {
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            return false;
        }
        if revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            if self.outcome.load(Ordering::Acquire) == OWNER_WATCH_EOF {
                return false;
            }
            // The wake pipe hung up without recording genuine EOF. Never stop a
            // live owner's authority/Caddy on an unexpected watcher exit; fall
            // back to bounded direct pipe checks instead.
            self.fallback = true;
            return managed::owner_pipe_open(self.input).is_ok();
        }
        true
    }

    fn fallback_owner_open(&self) -> bool {
        !self.fallback || managed::owner_pipe_open(self.input).is_ok()
    }
}

#[cfg(any(target_os = "macos", test))]
impl Drop for FifoWatch {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Event-driven watcher for the owner lifetime FIFO (`input`).
///
/// Uses [`FifoWatch`] on macOS (zero idle wakeups with explicit EOF outcome)
/// and direct `poll()` + [`drain_owner_pipe`] on Linux.
enum OwnerWatch {
    #[cfg(any(target_os = "macos", test))]
    Fifo(FifoWatch),
    #[cfg(not(target_os = "macos"))]
    Direct(libc::c_int),
}

impl OwnerWatch {
    fn new(input: libc::c_int) -> Result<Self, CandidateError> {
        #[cfg(target_os = "macos")]
        {
            Ok(Self::Fifo(FifoWatch::new(input)?))
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok(Self::Direct(input))
        }
    }

    fn poll_fd(&self) -> libc::c_int {
        match self {
            #[cfg(any(target_os = "macos", test))]
            Self::Fifo(watch) => watch.poll_fd(),
            #[cfg(not(target_os = "macos"))]
            Self::Direct(input) => *input,
        }
    }

    fn poll_timeout_cap_ms(&self) -> Option<i32> {
        match self {
            #[cfg(any(target_os = "macos", test))]
            Self::Fifo(watch) => watch.poll_timeout_cap_ms(),
            #[cfg(not(target_os = "macos"))]
            Self::Direct(_) => None,
        }
    }

    /// Handle a poll event on `poll_fd()`. Returns `true` if the owner is still
    /// present, `false` only when genuine EOF was observed.
    fn handle_event(&mut self, revents: libc::c_short) -> bool {
        match self {
            #[cfg(any(target_os = "macos", test))]
            Self::Fifo(watch) => watch.handle_event(revents),
            #[cfg(not(target_os = "macos"))]
            Self::Direct(input) => {
                if revents & libc::POLLNVAL != 0 {
                    return false;
                }
                drain_owner_pipe(*input)
            }
        }
    }

    fn fallback_owner_open(&self) -> bool {
        match self {
            #[cfg(any(target_os = "macos", test))]
            Self::Fifo(watch) => watch.fallback_owner_open(),
            #[cfg(not(target_os = "macos"))]
            Self::Direct(_) => true,
        }
    }
}

/// Serve until the owner is gone, a stop names this authority's receipt, or the
/// listener fails. Idle waits block indefinitely (`timeout = -1`) on both the
/// listener socket and [`OwnerWatch`], producing zero idle wakeups while still
/// noticing a closed named FIFO immediately on macOS and Linux (HACK-2720).
fn serve_clients(
    candidate: &Candidate,
    listener: &UnixListener,
    fingerprint: &str,
    budget: Option<certificates::Budget>,
    input: libc::c_int,
) -> Result<ServeEnd, CandidateError> {
    serve_clients_inner(
        candidate,
        listener,
        fingerprint,
        budget,
        input,
        #[cfg(test)]
        None,
    )
}

fn serve_clients_inner(
    candidate: &Candidate,
    listener: &UnixListener,
    fingerprint: &str,
    budget: Option<certificates::Budget>,
    input: libc::c_int,
    #[cfg(test)] poll_wakeups: Option<&std::sync::atomic::AtomicU64>,
) -> Result<ServeEnd, CandidateError> {
    // Catch an owner pipe that already reached EOF before watching.
    if managed::owner_pipe_open(input).is_err() {
        return Ok(ServeEnd::OwnerGone);
    }
    let owner_watch = OwnerWatch::new(input)?;
    serve_clients_with_watch(
        candidate,
        listener,
        fingerprint,
        budget,
        owner_watch,
        #[cfg(test)]
        poll_wakeups,
    )
}

enum ClientStep {
    Continue,
    Done,
    Stopped,
}

/// Drive a nonblocking client connection through read -> response -> immediate write.
///
/// Attempting both nonblocking `read()` and immediate `write()` in the same wakeup
/// eliminates 2-3 `poll()` cycles per `.hack` request while preserving exact framing,
/// `LIMIT`, slow-client deadline, and cooperative stop semantics.
fn drive_client(
    c: &mut Client,
    candidate: &Candidate,
    fingerprint: &str,
    budget: &mut Option<certificates::Budget>,
    lookup_cache: &mut publication::PublicationLookupCache,
) -> ClientStep {
    while c.response.is_none() {
        let mut bytes = [0u8; 1024];
        match c.stream.read(&mut bytes) {
            Ok(0) => return ClientStep::Done,
            Ok(n) => {
                if c.idle {
                    c.idle = false;
                    c.deadline = Instant::now() + REQUEST_TIMEOUT;
                }
                c.request.extend_from_slice(&bytes[..n]);
                if c.request.len() > LIMIT {
                    return ClientStep::Done;
                }
                if let Some(end) = c.request.windows(4).position(|b| b == b"\r\n\r\n") {
                    if end + 4 == c.request.len()
                        && parse_request_full(&c.request, RequestMode::Stop)
                            .is_ok_and(|req| req.target == fingerprint)
                    {
                        return ClientStep::Stopped;
                    }
                    let (out, keep_alive) = if end + 4 == c.request.len() {
                        answer(candidate, &c.request, budget, lookup_cache)
                    } else {
                        (response(400, b"{}", None, false), false)
                    };
                    c.request.clear();
                    c.response = Some(out);
                    c.sent = 0;
                    c.keep_alive = keep_alive;
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(_) => return ClientStep::Done,
        }
    }

    while let Some(out) = &c.response {
        match c.stream.write(&out[c.sent..]) {
            Ok(0) => return ClientStep::Done,
            Ok(n) => {
                c.sent += n;
                if c.sent == out.len() {
                    c.response = None;
                    c.sent = 0;
                    if !c.keep_alive {
                        return ClientStep::Done;
                    }
                    c.idle = true;
                    c.deadline = Instant::now() + KEEP_ALIVE_IDLE;
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(_) => return ClientStep::Done,
        }
    }

    ClientStep::Continue
}

fn serve_clients_with_watch(
    candidate: &Candidate,
    listener: &UnixListener,
    fingerprint: &str,
    mut budget: Option<certificates::Budget>,
    mut owner_watch: OwnerWatch,
    #[cfg(test)] poll_wakeups: Option<&std::sync::atomic::AtomicU64>,
) -> Result<ServeEnd, CandidateError> {
    let mut lookup_cache = publication::PublicationLookupCache::new();
    let mut clients: Vec<Client> = Vec::new();
    println!("ready");
    std::io::stdout().flush().map_err(state::io)?;
    loop {
        let now = Instant::now();
        clients.retain(|c| c.deadline > now);
        let mut fds = vec![
            libc::pollfd {
                fd: owner_watch.poll_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        fds.extend(clients.iter().map(|c| libc::pollfd {
            fd: c.stream.as_raw_fd(),
            events: if c.response.is_some() {
                libc::POLLOUT
            } else {
                libc::POLLIN
            },
            revents: 0,
        }));
        let client_timeout = clients
            .iter()
            .map(|c| {
                c.deadline
                    .saturating_duration_since(now)
                    .as_millis()
                    .clamp(1, i32::MAX as u128) as i32
            })
            .min();
        let timeout = match (client_timeout, owner_watch.poll_timeout_cap_ms()) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => -1,
        };
        let result = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if result < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(state::io(e));
        }
        #[cfg(test)]
        if let Some(counter) = poll_wakeups {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        // Input is only an owner-lifetime pipe; payload is never a command and
        // is discarded. Only genuine zero-byte EOF is the owner's exit.
        if fds[0].revents != 0 && !owner_watch.handle_event(fds[0].revents) {
            return Ok(ServeEnd::OwnerGone);
        }
        if !owner_watch.fallback_owner_open() {
            return Ok(ServeEnd::OwnerGone);
        }
        for index in (0..clients.len()).rev() {
            let events = fds[index + 2].revents;
            if events == 0 {
                continue;
            }
            if events & (libc::POLLERR | libc::POLLNVAL) != 0 {
                clients.swap_remove(index);
                continue;
            }
            let c = &mut clients[index];
            let ready = if c.response.is_some() {
                events & (libc::POLLOUT | libc::POLLHUP) != 0
            } else {
                events & (libc::POLLIN | libc::POLLHUP) != 0
            };
            if !ready {
                continue;
            }
            match drive_client(c, candidate, fingerprint, &mut budget, &mut lookup_cache) {
                ClientStep::Continue => {}
                ClientStep::Done => {
                    clients.swap_remove(index);
                }
                ClientStep::Stopped => return Ok(ServeEnd::Stopped),
            }
        }
        if fds[1].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(error());
        }
        if fds[1].revents & libc::POLLIN != 0 {
            for _ in 0..CLIENTS {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if clients.len() == CLIENTS {
                            // Evict the oldest idle keep-alive socket so pooled idle
                            // connections can never starve active requests or stop.
                            let victim = clients
                                .iter()
                                .enumerate()
                                .filter(|(_, c)| {
                                    c.idle && c.request.is_empty() && c.response.is_none()
                                })
                                .min_by_key(|(_, c)| c.deadline)
                                .map(|(idx, _)| idx);
                            if let Some(idx) = victim {
                                clients.swap_remove(idx);
                            } else {
                                continue;
                            }
                        }
                        stream.set_nonblocking(true).map_err(state::io)?;
                        let mut client = Client {
                            stream,
                            request: Vec::new(),
                            response: None,
                            sent: 0,
                            keep_alive: false,
                            idle: false,
                            deadline: Instant::now() + REQUEST_TIMEOUT,
                        };
                        match drive_client(
                            &mut client,
                            candidate,
                            fingerprint,
                            &mut budget,
                            &mut lookup_cache,
                        ) {
                            ClientStep::Continue => clients.push(client),
                            ClientStep::Done => {}
                            ClientStep::Stopped => return Ok(ServeEnd::Stopped),
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => return Err(state::io(e)),
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_authority_request_contract() {
        assert_eq!(
            parse(b"GET /lookup?hostname=API.Demo.Hack. HTTP/1.1\r\nHost: local\r\n\r\n").unwrap(),
            ("api.demo.hack".into(), false)
        );
        assert_eq!(parse(b"GET /route HTTP/1.1\r\nHost: api.demo.hack:443\r\nX-Forwarded-Host: api.demo.hack:443\r\n\r\n").unwrap(),("api.demo.hack".into(),true));
        assert_eq!(parse(b"GET /route HTTP/1.1\r\nHost: api.demo.localhost:18443\r\nX-Forwarded-Host: api.demo.localhost:18443\r\n\r\n").unwrap(),("api.demo.localhost".into(),true));
        for request in [
            "POST /route HTTP/1.1\r\nHost: a\r\n\r\n",
            "GET /route HTTP/1.1\r\nHost: a\r\n\r\n",
            "GET /route HTTP/1.1\r\nHost: evil.example\r\nX-Forwarded-Host: api.demo.localhost\r\n\r\n",
            "GET /route HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-Host: localhost\r\n\r\n",
            "GET /lookup?hostname=a/b HTTP/1.1\r\nHost: a\r\n\r\n",
            "GET /lookup?hostname=a HTTP/1.1\r\nHost: a\r\nhost: b\r\n\r\n",
            "GET /lookup?hostname=a HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n",
            "GET /lookup?hostname=a HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\n\r\n",
            "GET /ask?domain=a HTTP/1.1\r\nHost: a\r\n\r\n",
        ] {
            assert!(parse(request.as_bytes()).is_err());
        }
    }

    fn open_named_fifo_pair(fifo_path: &Path) -> (fs::File, fs::File) {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::OpenOptionsExt;

        let c_path = CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c_path` is a NUL-terminated path in our private temp directory.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let reader = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(fifo_path)
            .unwrap();
        let writer = fs::OpenOptions::new().write(true).open(fifo_path).unwrap();
        // Switch reader back to blocking mode so it matches production stdin.
        // SAFETY: `reader` is an open file descriptor owned by this function.
        let flags = unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0);
        // SAFETY: clearing O_NONBLOCK on our own reader descriptor.
        assert_eq!(
            unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK) },
            0
        );
        (reader, writer)
    }

    #[test]
    fn serving_loop_has_zero_idle_wakeups_and_exits_immediately_on_fifo_eof() {
        use std::sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        };

        let root = crate::private_test_root(&crate::socket_test_parent(), "hack-auth-idle");
        let candidate = Candidate::discover(&root).unwrap();
        let sock_path = root.join("auth.sock");
        let fifo_path = root.join("owner.fifo");
        let (reader, mut writer) = open_named_fifo_pair(&fifo_path);

        let listener = UnixListener::bind(&sock_path).unwrap();
        listener.set_nonblocking(true).unwrap();

        let poll_wakeups = Arc::new(AtomicU64::new(0));
        let wakeups_for_thread = Arc::clone(&poll_wakeups);
        let read_fd = reader.as_raw_fd();
        let fingerprint = "a".repeat(64);
        let handle = std::thread::spawn(move || {
            serve_clients_inner(
                &candidate,
                &listener,
                &fingerprint,
                None,
                read_fd,
                Some(&wakeups_for_thread),
            )
        });

        // Sleep longer than the historical 1000ms OWNER_CHECK_MS poll timeout.
        // An idle authority must block in poll(..., -1) with zero wakeups.
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(
            poll_wakeups.load(Ordering::Relaxed),
            0,
            "idle serving loop woke up while waiting on open named FIFO"
        );
        assert!(!handle.is_finished());

        // Stray bytes on the owner FIFO are discarded without terminating the server.
        writer.write_all(b"ignored-stray-bytes\n").unwrap();
        writer.flush().unwrap();
        std::thread::sleep(Duration::from_millis(150));
        assert!(!handle.is_finished());
        #[cfg(target_os = "macos")]
        assert_eq!(
            poll_wakeups.load(Ordering::Relaxed),
            0,
            "stray FIFO payload should be drained by watcher without waking poll"
        );

        // Closing the writer delivers EOF immediately and terminates with OwnerGone.
        let eof_start = Instant::now();
        drop(writer);
        let ended = handle.join().unwrap().unwrap();
        let eof_latency = eof_start.elapsed();
        assert_eq!(ended, ServeEnd::OwnerGone);
        assert!(
            eof_latency < Duration::from_millis(500),
            "FIFO EOF took too long to exit serving loop: {eof_latency:?}"
        );
        #[cfg(target_os = "macos")]
        assert_eq!(poll_wakeups.load(Ordering::Relaxed), 1);

        drop(reader);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn serving_loop_handles_http_requests_and_cooperative_stop() {
        let root = crate::private_test_root(&crate::socket_test_parent(), "hack-auth-stop");
        let candidate = Candidate::discover(&root).unwrap();
        let sock_path = root.join("auth.sock");
        let fifo_path = root.join("owner.fifo");
        let (reader, writer) = open_named_fifo_pair(&fifo_path);

        let listener = UnixListener::bind(&sock_path).unwrap();
        listener.set_nonblocking(true).unwrap();

        let read_fd = reader.as_raw_fd();
        let fingerprint = "b".repeat(64);
        let fp_for_thread = fingerprint.clone();
        let handle = std::thread::spawn(move || {
            serve_clients_inner(&candidate, &listener, &fp_for_thread, None, read_fd, None)
        });

        let send_request = |req: &str| -> String {
            let mut stream = UnixStream::connect(&sock_path).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream.write_all(req.as_bytes()).unwrap();
            let mut reply = String::new();
            let _ = stream.read_to_string(&mut reply);
            reply
        };

        let missing = send_request(
            "GET /lookup?hostname=missing.demo.hack HTTP/1.1\r\nHost: local\r\nConnection: close\r\n\r\n",
        );
        assert!(
            missing.starts_with("HTTP/1.1 403 Forbidden\r\n"),
            "{missing}"
        );

        let bad = send_request("GET /unknown HTTP/1.1\r\nHost: local\r\n\r\n");
        assert!(bad.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{bad}");

        // Cooperative stop exits promptly even while owner FIFO writer remains open.
        let stop_start = Instant::now();
        let mut stop_stream = UnixStream::connect(&sock_path).unwrap();
        stop_stream
            .write_all(
                format!(
                    "POST /stop?identity={fingerprint} HTTP/1.1\r\nHost: local\r\nContent-Length: 0\r\n\r\n"
                )
                .as_bytes(),
            )
            .unwrap();
        drop(stop_stream);

        let ended = handle.join().unwrap().unwrap();
        assert_eq!(ended, ServeEnd::Stopped);
        assert!(stop_start.elapsed() < Duration::from_millis(500));

        // Closing reader and writer after cooperative stop must not race or panic.
        drop(reader);
        drop(writer);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn injected_fifo_read_error_does_not_cause_false_owner_gone() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let root = crate::private_test_root(&crate::socket_test_parent(), "hack-auth-read-err");
        let candidate = Candidate::discover(&root).unwrap();
        let sock_path = root.join("auth.sock");
        let fifo_path = root.join("owner.fifo");
        let (reader, writer) = open_named_fifo_pair(&fifo_path);

        let listener = UnixListener::bind(&sock_path).unwrap();
        listener.set_nonblocking(true).unwrap();

        let injected_errors = Arc::new(AtomicUsize::new(0));
        let errors_for_reader = Arc::clone(&injected_errors);
        let watch = OwnerWatch::Fifo(
            FifoWatch::new_with_reader(
                reader.as_raw_fd(),
                Box::new(move |fd, buf| {
                    let count = errors_for_reader.fetch_add(1, Ordering::SeqCst);
                    if count < 3 {
                        return Err(std::io::Error::from_raw_os_error(libc::EIO));
                    }
                    raw_fifo_read(fd, buf)
                }),
            )
            .unwrap(),
        );

        let fingerprint = "c".repeat(64);
        let handle = std::thread::spawn(move || {
            serve_clients_with_watch(&candidate, &listener, &fingerprint, None, watch, None)
        });

        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while injected_errors.load(Ordering::SeqCst) < 3 {
            assert!(
                Instant::now() < wait_deadline,
                "watcher did not retry injected FIFO read errors"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        // Allow extra time after the third error so a buggy watcher that exits
        // on EIO would already have woken poll() and terminated the server.
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            !handle.is_finished(),
            "unexpected FIFO read errors caused false OwnerGone while writer was open"
        );

        // The authority must still be actively serving requests.
        let mut stream = UnixStream::connect(&sock_path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream
            .write_all(
                b"GET /lookup?hostname=still-alive.demo.hack HTTP/1.1\r\nHost: local\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
        let mut reply = String::new();
        let _ = stream.read_to_string(&mut reply);
        assert!(
            reply.starts_with("HTTP/1.1 403 Forbidden\r\n"),
            "expected live authority reply after transient FIFO read errors, got: {reply}"
        );

        // Once the real writer closes, genuine EOF still ends serving promptly.
        let eof_start = Instant::now();
        drop(writer);
        let ended = handle.join().unwrap().unwrap();
        assert_eq!(ended, ServeEnd::OwnerGone);
        assert!(
            eof_start.elapsed() < Duration::from_millis(500),
            "genuine EOF after transient read errors took too long: {:?}",
            eof_start.elapsed()
        );

        drop(reader);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn serving_loop_supports_http11_keep_alive_and_fast_path_io() {
        let root = crate::private_test_root(&crate::socket_test_parent(), "hack-auth-ka");
        let candidate = Candidate::discover(&root).unwrap();
        let sock_path = root.join("auth.sock");
        let fifo_path = root.join("owner.fifo");
        let (reader, writer) = open_named_fifo_pair(&fifo_path);

        let listener = UnixListener::bind(&sock_path).unwrap();
        listener.set_nonblocking(true).unwrap();

        let read_fd = reader.as_raw_fd();
        let fingerprint = "d".repeat(64);
        let fp_for_thread = fingerprint.clone();
        let handle = std::thread::spawn(move || {
            serve_clients_inner(&candidate, &listener, &fp_for_thread, None, read_fd, None)
        });

        // Read a single framed HTTP/1.1 response using Content-Length without waiting for EOF.
        let read_http_response = |stream: &mut UnixStream| -> String {
            let mut raw = Vec::new();
            let mut buf = [0u8; 512];
            loop {
                let n = stream.read(&mut buf).unwrap();
                assert!(n > 0, "unexpected EOF while reading keep-alive response");
                raw.extend_from_slice(&buf[..n]);
                if let Some(end) = raw.windows(4).position(|b| b == b"\r\n\r\n") {
                    let headers = std::str::from_utf8(&raw[..end]).unwrap();
                    let content_len: usize = headers
                        .split("\r\n")
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap();
                    if raw.len() >= end + 4 + content_len {
                        return String::from_utf8(raw).unwrap();
                    }
                }
            }
        };

        // Reuse ONE UnixStream across multiple sequential HTTP/1.1 requests.
        let mut persistent = UnixStream::connect(&sock_path).unwrap();
        persistent
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        for idx in 0..5 {
            let req =
                format!("GET /lookup?hostname=app-{idx}.demo.hack HTTP/1.1\r\nHost: local\r\n\r\n");
            persistent.write_all(req.as_bytes()).unwrap();
            let resp = read_http_response(&mut persistent);
            assert!(
                resp.starts_with("HTTP/1.1 403 Forbidden\r\n"),
                "req {idx}: {resp}"
            );
            assert!(
                resp.contains("Connection: keep-alive\r\n"),
                "req {idx} missing keep-alive header: {resp}"
            );
        }

        // Explicit Connection: close on the same persistent socket closes cleanly after reply.
        persistent
            .write_all(
                b"GET /lookup?hostname=final.demo.hack HTTP/1.1\r\nHost: local\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
        let mut closing_reply = String::new();
        persistent.read_to_string(&mut closing_reply).unwrap();
        assert!(closing_reply.starts_with("HTTP/1.1 403 Forbidden\r\n"));
        assert!(closing_reply.contains("Connection: close\r\n"));

        // Malformed request always responds 400 with Connection: close and hits EOF promptly.
        let mut bad = UnixStream::connect(&sock_path).unwrap();
        bad.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        bad.write_all(b"GET /bad HTTP/1.1\r\nHost: local\r\n\r\n")
            .unwrap();
        let mut bad_reply = String::new();
        bad.read_to_string(&mut bad_reply).unwrap();
        assert!(bad_reply.starts_with("HTTP/1.1 400 Bad Request\r\n"));
        assert!(bad_reply.contains("Connection: close\r\n"));

        // Slow partial second request on a reused keep-alive connection still expires within REQUEST_TIMEOUT.
        let mut slow_reuse = UnixStream::connect(&sock_path).unwrap();
        slow_reuse
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        slow_reuse
            .write_all(b"GET /lookup?hostname=first.demo.hack HTTP/1.1\r\nHost: local\r\n\r\n")
            .unwrap();
        let first = read_http_response(&mut slow_reuse);
        assert!(first.contains("Connection: keep-alive\r\n"));
        slow_reuse.write_all(b"GET /route").unwrap();
        let mut eof_probe = [0u8; 1];
        assert_eq!(slow_reuse.read(&mut eof_probe).unwrap(), 0);

        drop(writer);
        assert_eq!(handle.join().unwrap().unwrap(), ServeEnd::OwnerGone);
        drop(reader);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fifo_watch_hangup_without_eof_outcome_does_not_report_owner_gone() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicU8},
        };

        let root = crate::private_test_root(&std::env::temp_dir(), "hack-auth-spurious-hup");
        let fifo_path = root.join("owner.fifo");
        let (reader, writer) = open_named_fifo_pair(&fifo_path);
        let (wake_read, wake_write) = std::io::pipe().unwrap();
        // Close wake_write without setting OWNER_WATCH_EOF (simulating a watcher
        // thread that exited abnormally without observing a zero-byte read).
        drop(wake_write);

        let mut watch = FifoWatch {
            input: reader.as_raw_fd(),
            wake_read,
            stop: Arc::new(AtomicBool::new(false)),
            outcome: Arc::new(AtomicU8::new(OWNER_WATCH_ALIVE)),
            thread: None,
            fallback: false,
        };

        assert!(
            watch.handle_event(libc::POLLHUP),
            "POLLHUP without explicit OWNER_WATCH_EOF must not report OwnerGone while writer is open"
        );
        assert!(watch.fallback);
        assert_eq!(watch.poll_fd(), -1);
        assert_eq!(watch.poll_timeout_cap_ms(), Some(1000));
        assert!(watch.fallback_owner_open());

        // Closing the real FIFO writer is still detected via the fallback check.
        drop(writer);
        assert!(!watch.fallback_owner_open());

        drop(reader);
        let _ = fs::remove_dir_all(&root);
    }
}
