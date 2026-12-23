//! Read-only, version-gated hackd requests. Only connect to this user's
//! Unix peer. Once a probe starts a failed request cannot transfer or replay.
use super::paths::Paths;
use crate::{
    cli::{Invocation, VERSION},
    output,
    process::{http, interrupted_exit, unix},
    settings,
};
use serde_json::Value;
use std::{
    io::{self, IsTerminal, Write},
    process::ExitCode,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

const MAX_BODY: usize = 1024 * 1024;
const REQUEST: Duration = Duration::from_secs(1);

struct Reply {
    status: u16,
    body: Vec<u8>,
    peer: Option<u32>,
}

// Trust the kernel's identity for the peer that passed the version check,
// never the pid in its JSON. A restarted socket needs a new invocation.
pub(super) fn compatible_peer(paths: &Paths, signal: &AtomicUsize) -> Option<u32> {
    let api = Api::probe(paths, REQUEST, signal);
    api.compatible().then_some(api.peer?)
}

fn request(
    paths: &Paths,
    route: &str,
    timeout: Duration,
    signal: &AtomicUsize,
    pid: Option<u32>,
) -> Option<Reply> {
    if interrupted_exit(signal).is_some() || !paths.can_probe() {
        return None;
    }
    let until = Instant::now() + timeout;
    let mut stream = unix::connect(&paths.socket, until)?;
    let peer = unix::peer_pid(&stream);
    if (peer.is_none() && !unix::own_peer(&stream))
        || (pid.is_some() && pid != peer)
        || interrupted_exit(signal).is_some()
    {
        return None;
    }
    stream
        .set_write_timeout(Some(until.checked_duration_since(Instant::now())?))
        .ok()?;
    stream
        .set_read_timeout(Some(Duration::from_millis(25)))
        .ok()?;
    write!(stream,"GET {route} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAccept-Encoding: identity\r\n\r\n").ok()?;
    let (status, body) = http::receive(&mut stream, until, signal, MAX_BODY).ok()?;
    Some(Reply { status, body, peer })
}

#[derive(Default)]
pub(super) struct Api {
    peer: Option<u32>,
    pub reachable: bool,
    pub ok: bool,
    pub pid: Option<i64>,
    pub version: Option<String>,
}
impl Api {
    pub fn compatible(&self) -> bool {
        self.version.as_deref() == Some(VERSION)
    }
    pub fn probe(paths: &Paths, timeout: Duration, signal: &AtomicUsize) -> Self {
        Self::read(paths, timeout, signal, None)
    }
    pub(in crate::daemon) fn owned(paths: &Paths, pid: u32, signal: &AtomicUsize) -> Self {
        Self::read(paths, Duration::from_millis(500), signal, Some(pid))
    }
    fn read(paths: &Paths, timeout: Duration, signal: &AtomicUsize, pid: Option<u32>) -> Self {
        let Some(Reply { status, body, peer }) = request(paths, "/v1/status", timeout, signal, pid)
        else {
            return Self::default();
        };
        let json = serde_json::from_slice::<Value>(&body).unwrap_or_default();
        Self {
            peer,
            reachable: true,
            ok: (200..300).contains(&status),
            pid: json["pid"].as_i64(),
            version: json["version"].as_str().map(str::to_owned),
        }
    }
}

pub(super) fn may_autostart(cmd: &Invocation) -> Option<bool> {
    Some(
        settings::var("HACK_DAEMON_AUTOSTART_DISABLE")? != "1"
            && settings::var("HACK_CANDIDATE_ENTRYPOINT")?.is_empty()
            && !cmd.flag("no-interactive")
            && !settings::non_interactive()?
            && io::stdin().is_terminal()
            && io::stdout().is_terminal()
            && crate::config::daemon_auto_start()?,
    )
}

pub(super) fn metrics(paths: &Paths, pid: u32, signal: &AtomicUsize) -> io::Result<ExitCode> {
    let data = request(paths, "/v1/metrics", REQUEST, signal, Some(pid))
        .filter(|reply| (200..300).contains(&reply.status))
        .and_then(|reply| serde_json::from_slice::<Value>(&reply.body).ok());
    if let Some(code) = interrupted_exit(signal) {
        return Ok(code);
    }
    if let Some(data) = data
        && !data.is_null()
        && data != false
        && data != ""
        && data.as_f64() != Some(0.0)
    {
        output::json(data)?;
        return Ok(ExitCode::SUCCESS);
    }
    unavailable(signal)
}

pub(super) fn unavailable(signal: &AtomicUsize) -> io::Result<ExitCode> {
    if let Some(code) = interrupted_exit(signal) {
        return Ok(code);
    }
    output::diagnostic("WARN: hackd metrics unavailable (daemon not running or incompatible)");
    Ok(ExitCode::FAILURE)
}

pub(super) fn projects(
    paths: &Paths,
    cmd: &Invocation,
    filter: Option<&str>,
    signal: &AtomicUsize,
    pid: u32,
) -> Option<Value> {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    if let Some(name) = filter {
        query.append_pair("filter", name);
    }
    for (key, flag) in [
        ("include_global", "include-global"),
        ("include_unregistered", "all"),
        ("include_meta", "meta"),
        ("summary", "summary"),
        ("profile", "timings"),
    ] {
        query.append_pair(key, if cmd.flag(flag) { "true" } else { "false" });
    }
    let route = format!("/v1/projects?{}", query.finish());
    let Reply {
        status: code, body, ..
    } = request(paths, &route, REQUEST, signal, Some(pid))?;
    (200..300).contains(&code).then_some(())?;
    serde_json::from_slice(&body).ok()
}
