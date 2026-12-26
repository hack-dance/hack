//! Compose reads share a deadline and process-group lifetime. Never give an
//! external program a launch envelope, login session or Hack key material.
use crate::{
    process::{Kind, Task},
    settings,
};
use std::{
    io,
    os::unix::process::ExitStatusExt,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

pub(super) fn command() -> Command {
    command_at("docker")
}

/// A caller that already chose the executable must run that same file.
pub(super) fn command_at(file: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = crate::process::tool(file);
    if settings::pending_candidate() {
        cmd.env_remove("HACK_NATIVE_BINARY")
            .env_remove("HACK_NATIVE_HOME")
            .env("HACK_RUNTIME_BACKEND", "compose");
    }
    cmd
}

pub(super) struct Response {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// stdout is usable for partial inspect results only. A status listing must
/// check the exit code before interpreting any of the captured bytes.
pub(super) fn read(
    command: &mut Command,
    signal: &AtomicUsize,
    end: Instant,
) -> io::Result<Response> {
    let check = || {
        if signal.load(Ordering::Relaxed) != 0 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if Instant::now() >= end {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok::<(), io::Error>(())
    };
    check()?;
    let mut task = Task::start(command, Kind::Status)?;
    let mut stderr = Vec::new();
    loop {
        check()?;
        let done = task.poll(|_, line| {
            // Never retain a truncated diagnostic line for quotation.
            if stderr.len() + line.len() < 128 * 1024 {
                stderr.extend_from_slice(line);
                stderr.push(b'\n');
            }
        })?;
        if done.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    let status = task.exit_status().ok_or(io::ErrorKind::InvalidData)?;
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    // A failed command still has a real exit status and bounded diagnostic
    // even if it overfilled stdout or a child kept a pipe open past exit.
    // Never use a partial document as a successful listing or inspection.
    let captured = match task.completed_output() {
        Some(bytes) => bytes,
        None if code != 0 => &[],
        None => return Err(io::Error::other("incomplete Docker output")),
    };
    Ok(Response {
        code,
        stdout: String::from_utf8_lossy(captured).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}
