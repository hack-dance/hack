//! Read the selected Hack home and query its daemon for metrics and projects.
mod api;
pub(crate) mod control;
mod paths;
mod service;
pub(crate) use service::audit;
mod status;
use crate::{
    cli::Invocation,
    output::stream,
    process::{QuitSignals, interrupted_exit},
    settings,
};
use std::{io, process::ExitCode, sync::atomic::AtomicUsize};

// The daemon truncates in place before exceeding this limit (daemon/logger.ts).
// Leave older, unbounded files to the compatibility reader.
const LOG_BYTES: usize = 5 * 1024 * 1024;

fn write(text: &str, tail: usize, signal: &AtomicUsize) -> io::Result<ExitCode> {
    if text.is_empty() {
        stream::line(io::stderr(), "WARN: No hackd logs found yet", signal)?;
        return Ok(interrupted_exit(signal).unwrap_or(ExitCode::FAILURE));
    }
    let nonblank = |line: &&str| !settings::trim(line).is_empty();
    // Count nonblank entries without allocating one pointer per line. Keep
    // the first partial line left by daemon log truncation.
    let mut skip = 0;
    if tail > 0 {
        skip = text
            .split('\n')
            .filter(nonblank)
            .count()
            .saturating_sub(tail);
    }
    stream::write(signal, |out| {
        let mut lines = text.split('\n').filter(nonblank).skip(skip).peekable();
        if lines.peek().is_none() {
            return out.write_all(b"\n");
        }
        for line in lines {
            writeln!(out, "{line}")?;
        }
        Ok(())
    })
}

pub fn logs(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["tail", "no-interactive"]) {
        return None;
    }
    // At this point invalid separate words are already parser errors.
    // An inline non-number, like an omitted value, uses the default.
    let tail = cmd
        .value("tail")
        .and_then(crate::cli::tail_count)
        .unwrap_or(200);
    let home = settings::activated_cli_home()
        .ok()?
        .or_else(settings::home)?;
    let path = settings::absolute(&home)?.join("daemon/hackd.log");
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let read = settings::read_regular(&path, LOG_BYTES);
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    let bytes = match read {
        Ok(bytes) => bytes,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
            ) =>
        {
            Vec::new()
        }
        Err(_) => return None,
    };
    // Bun.file(...).text() consumes a UTF-8 BOM. Preserve the existing
    // decoder for legacy UTF-16 documents.
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        return None;
    }
    let text = String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes));
    Some(write(&text, tail, signal))
}

pub fn read(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["no-interactive", "json"]) {
        return None;
    }
    let metrics = cmd.path == "daemon metrics";
    let home = settings::absolute(
        &settings::activated_cli_home()
            .ok()?
            .or_else(settings::home)?,
    )?;
    let paths = paths::Paths::resolve(&home)?;
    let signals = QuitSignals::listen().ok()?;
    if metrics {
        return Some(
            match read_peer(&paths, cmd, &signals.status, || Some(()))? {
                ReadPeer::Ready(pid) => api::metrics(&paths, pid, &signals.status),
                ReadPeer::Disabled | ReadPeer::Unavailable => api::unavailable(&signals.status),
            },
        );
    }
    let plan = service::Plan::resolve(&home)?;
    Some(status::status(
        &paths,
        plan,
        cmd.flag("json"),
        &signals.status,
    ))
}

enum ReadPeer {
    Disabled,
    Unavailable,
    Ready(u32),
}

/// A failed probe never authorizes a launch. A fresh child has already
/// passed the launcher's version and ownership checks.
fn read_peer(
    paths: &paths::Paths,
    cmd: &Invocation,
    signal: &AtomicUsize,
    preflight: impl FnOnce() -> Option<()>,
) -> Option<ReadPeer> {
    let existing = paths.can_probe();
    if !existing && !api::may_autostart(cmd)? {
        return Some(ReadPeer::Disabled);
    }
    preflight()?;
    let pid = if existing {
        api::compatible_peer(paths, signal)
    } else {
        control::start_for_read(paths, signal)?.ok()
    };
    Some(pid.map_or(ReadPeer::Unavailable, ReadPeer::Ready))
}

/// A cache miss permits direct observation, never another client launch.
#[derive(Default)]
pub(crate) struct ProjectQuery {
    attempted: bool,
}

impl ProjectQuery {
    pub(crate) fn attempted(&self) -> bool {
        self.attempted
    }

    pub(crate) fn read(
        &mut self,
        root: &std::path::Path,
        cmd: &Invocation,
        filter: Option<&str>,
        timings: &crate::output::Timings,
        signal: &AtomicUsize,
        preflight: impl FnOnce() -> Option<()>,
    ) -> Option<Option<serde_json::Value>> {
        let paths = paths::Paths::resolve(root)?;
        timings.measure("daemon_request_ms", || {
            let peer = read_peer(&paths, cmd, signal, preflight)?;
            self.attempted = !matches!(peer, ReadPeer::Disabled);
            Some(match peer {
                ReadPeer::Ready(pid) => api::projects(&paths, cmd, filter, signal, pid),
                _ => None,
            })
        })
    }
}

/// Reconcile only an installed login service with a live daemon in the
/// selected home. Avoid querying a host manager for an absent service.
pub(crate) fn post_update_running(signal: &AtomicUsize) -> Option<bool> {
    let home = settings::absolute(
        &settings::activated_cli_home()
            .ok()?
            .or_else(settings::home)?,
    )?;
    let plan = service::Plan::resolve(&home)?;
    if !plan.allowed {
        return None;
    }
    String::from_utf8(settings::read_regular(&plan.path, 1024 * 1024).ok()?).ok()?;
    let paths = paths::Paths::resolve(&home)?;
    if !paths.can_probe() {
        return Some(false);
    }
    let Some(pid) = status::read_pid(&paths.root)
        .filter(|p| status::running(*p))
        .and_then(|pid| u32::try_from(pid).ok())
    else {
        return Some(false);
    };
    Some(api::Api::owned(&paths, pid, signal).reachable)
}
