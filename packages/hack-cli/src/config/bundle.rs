//! The linked compiler must not hide an incomplete or mismatched installation.
//! A packaged CLI also uses its sibling for commands that need the transport.
//! Only the protocol crosses this boundary. Files and project settings stay local.
use super::error;
use crate::{
    launcher,
    process::{Kind, Task},
};
use serde_json::Value;
use std::{
    io,
    path::Path,
    process::{Command, ExitCode},
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

pub(super) fn interrupted(signal: &AtomicUsize) -> Option<ExitCode> {
    let caught = signal.load(Ordering::Relaxed);
    (caught != 0).then(|| ExitCode::from(128 + caught as u8))
}

pub(super) fn check(
    exe: &Path,
    machine: bool,
    signal: &AtomicUsize,
) -> Option<io::Result<ExitCode>> {
    check_with(exe, signal, |code, reason| {
        error(machine, code, reason, &[])
    })
}

/// The single-value command has a fixed diagnostic for every setup error.
/// Do not send the normal config error envelope to its value stream.
pub(super) fn check_with(
    exe: &Path,
    signal: &AtomicUsize,
    failure: impl FnOnce(&'static str, &'static str) -> io::Result<ExitCode>,
) -> Option<io::Result<ExitCode>> {
    if let Some(exit) = interrupted(signal) {
        return Some(Ok(exit));
    }
    // A standalone cargo build includes the compiler. A versioned release
    // remains a bundle even when both adjacent programs have disappeared.
    if !option_env!("HACK_CLI_BUILD_VERSION").is_some_and(|s| !s.is_empty())
        && launcher::companion(exe)
            .symlink_metadata()
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    {
        return None;
    }

    let compiler = exe.with_file_name("hack-config-compiler");
    let task = Task::start(
        Command::new(compiler)
            .arg("--protocol")
            .env_clear()
            .env("PATH", "/usr/bin:/bin"),
        Kind::Status,
    );
    let result = task.map(|t| t.inspection(signal, Duration::from_secs(10)));
    if let Some(exit) = interrupted(signal) {
        return Some(Ok(exit));
    }
    let fail = |code, reason| Some(failure(code, reason));
    let document = match result {
        Err(_) => {
            return fail(
                "E_COMPILER_MISSING",
                "Native configuration compiler is unavailable. Install its matching bundle, or run `hack update --repair` (for standalone installs) or reinstall with hack-install.sh.",
            );
        }
        Ok(Err(e)) if e.kind() == io::ErrorKind::TimedOut => {
            return fail(
                "E_COMPILER_TIMEOUT",
                "Native configuration compiler timed out.",
            );
        }
        Ok(Err(_)) => {
            return fail(
                "E_COMPILER_RESPONSE",
                "Native configuration compiler request failed.",
            );
        }
        Ok(Ok(bytes)) => bytes,
    };
    let Ok(actual) = serde_json::from_slice::<Value>(&document) else {
        return fail(
            "E_COMPILER_RESPONSE",
            "Native configuration compiler returned invalid JSON.",
        );
    };
    // Require the capabilities of our linked compiler, permitting additive
    // fields in the companion's protocol.
    if let Value::Object(expected) = hack_config_compiler::protocol()
        && expected.iter().all(|(k, v)| actual.get(k) == Some(v))
    {
        return None;
    }
    fail(
        "E_COMPILER_VERSION",
        "Native configuration compiler version mismatch.",
    )
}
