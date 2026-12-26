//! Read the selected Hack home and query its daemon for metrics and projects.
mod api;
pub(crate) mod control;
mod paths;
mod service;
pub(crate) use service::audit;
mod status;
use crate::{
    cli::Invocation,
    host::Program,
    inputs::absent,
    output::stream,
    process::{QuitSignals, interrupted_exit},
    settings,
};
use std::{
    borrow::Cow, fs::File, io, os::unix::fs::FileExt, path::Path, process::ExitCode,
    sync::atomic::AtomicUsize,
};

// The daemon truncates in place before exceeding this limit (daemon/logger.ts).
// For older logs, read at most this much plus the encoding marker.
const LOG_BYTES: u64 = 5 * 1024 * 1024;

/// A home the daemon has never used has no process or API to observe. The
/// inner value explains why it could not start there. None leaves any
/// existing state, or a socket path that cannot be resolved, to its owner.
pub(crate) fn unused(home: &Path) -> Option<Option<String>> {
    let paths = paths::Paths::resolve(home)?;
    (absent(&paths.root) && absent(&paths.socket)).then_some(paths.refusal)
}

/// Whether `audit` can describe the login service from plain inputs. A
/// linked unit needs the reader that follows it. A manager program that
/// another account can replace must not run at all.
pub(crate) fn service_auditable(home: &Path) -> Option<bool> {
    let plan = service::Plan::resolve(home)?;
    if !plan.allowed {
        return Some(true);
    }
    let unit = absent(&plan.path)
        || settings::read_regular(&plan.path, 1024 * 1024)
            .is_ok_and(|bytes| std::str::from_utf8(&bytes).is_ok());
    let programs = ["systemctl", "loginctl"]
        .into_iter()
        .filter_map(Program::on_path)
        .all(|path| paths::trusted(&path).is_ok());
    Some(unit && programs)
}

struct LogWindow {
    bytes: Vec<u8>,
    partial: bool,
    utf16: bool,
}

impl LogWindow {
    fn read(file: &File, len: u64) -> io::Result<Self> {
        let mut start = len.saturating_sub(LOG_BYTES);
        let mut marker = [0; 2];
        // The pinned Bun reader treats a two-byte file as plain UTF-8.
        if len > 2 {
            file.read_exact_at(&mut marker, 0)?;
        }
        let utf16 = marker == [0xff, 0xfe];
        let partial = start != 0;
        if utf16 {
            // Skip the initial marker and start on a whole code unit.
            start = start.max(2).next_multiple_of(2);
        }
        let mut bytes = vec![0; (len - start) as usize];
        file.read_exact_at(&mut bytes, start)?;
        Ok(Self {
            bytes,
            partial,
            utf16,
        })
    }

    fn text(&self) -> Cow<'_, str> {
        let raw = self.bytes.as_slice();
        if self.utf16 {
            // A trailing odd byte is ignored. Unpaired surrogates become U+FFFD.
            let units = raw
                .chunks_exact(2)
                .map(|u| u16::from_le_bytes([u[0], u[1]]));
            return char::decode_utf16(units)
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect::<String>()
                .into();
        }
        String::from_utf8_lossy(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw))
    }
}

fn nonblank(line: &&str) -> bool {
    !settings::trim(line).is_empty()
}

fn write(text: &str, tail: usize, signal: &AtomicUsize) -> io::Result<ExitCode> {
    if text.is_empty() {
        stream::line(io::stderr(), "WARN: No hackd logs found yet", signal)?;
        return Ok(interrupted_exit(signal).unwrap_or(ExitCode::FAILURE));
    }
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
    let managed = settings::activated_cli_home().ok()?;
    if managed.is_none()
        && let Some(message) = settings::cli_home_error()
    {
        return Some(crate::output::closed(false, message));
    }
    let home = managed.or_else(settings::home)?;
    let path = settings::absolute(&home)?.join("daemon/hackd.log");
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let limit = if tail == 0 { LOG_BYTES } else { u64::MAX };
    let read = settings::with_regular(&path, limit, LogWindow::read);
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    let window = match read {
        Ok(window) => window,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
            ) =>
        {
            return Some(write("", tail, signal));
        }
        Err(_) => return interrupted_exit(signal).map(Ok),
    };
    let text = window.text();
    if window.partial {
        // The window may start in a character or a record. Only take over
        // when complete nonblank records alone satisfy the entire request.
        let complete = text
            .split_once('\n')
            .map(|(_, lines)| lines)
            .filter(|lines| lines.rsplit('\n').filter(nonblank).nth(tail - 1).is_some());
        let Some(complete) = complete else {
            return interrupted_exit(signal).map(Ok);
        };
        return Some(write(complete, tail, signal));
    }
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
