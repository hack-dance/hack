//! An interactive session belongs to a native home, even after its project
//! has stopped. Observation takes no mutation lock. Reconciliation can retire
//! evidence, so keep its existing killable process boundary and never replay it.
use super::*;
use crate::{
    config::{self, Engine},
    process::{QuitSignals, Task, interrupted_exit},
};
use hack_runtime_core::provider::interactive_evidence::Listing;
use std::{fmt::Write, sync::atomic::AtomicUsize, time::Duration};

const LIMIT: Duration = Duration::from_secs(15);
const TIMED_OUT: &str = "Native runtime request timed out; inspect owned state before retrying.";
const UNCONFIRMED: &str = "Native runtime request failed; inspect owned state before retrying.";

fn failure(bytes: &[u8]) -> Option<String> {
    if bytes.len() > 1024 * 1024 {
        return None;
    }
    let error: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let code = error.get("code")?.as_str()?;
    if !(1..=64).contains(&code.len())
        || !code.as_bytes()[0].is_ascii_lowercase()
        || !code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return None;
    }
    let mut line =
        format!("Native runtime request failed ({code}); inspect owned state before retrying.");
    if error["message_fixed"] == true
        && let Some(detail) = error["message"].as_str()
        && (1..=400).contains(&detail.len())
        && detail.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
    {
        line.push_str(" Runtime: ");
        line.push_str(detail);
    }
    Some(line)
}

fn request(
    binary: &Path,
    home: &Path,
    reconcile: bool,
    signal: &AtomicUsize,
) -> Result<Listing, String> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if !reconcile {
        let home = home.to_owned();
        return crate::process::bounded_read(signal, LIMIT, move || {
            let candidate = hack_runtime_core::Candidate::discover_installed(&home)?;
            Listing::read(&candidate, None)
        })
        .ok_or_else(|| TIMED_OUT.to_owned())?
        .map_err(failed);
    }

    let mut command = runtime_command(binary, home, &["graph", "interactive-sessions"])?;
    if reconcile {
        command.arg("--reconcile");
    }
    command.arg("--json");
    let result = Task::capture(&mut command, &[], signal, LIMIT).map_err(|e| match e.kind() {
        io::ErrorKind::TimedOut => TIMED_OUT,
        _ => UNCONFIRMED,
    })?;
    if !result.status.success() {
        return Err(failure(&result.stderr).unwrap_or_else(|| UNCONFIRMED.into()));
    }
    Listing::parse(&result.stdout).map_err(str::to_owned)
}

fn render(report: &Listing, json: bool) -> io::Result<String> {
    if json {
        return Ok(serde_json::to_string(report)?);
    }
    let mut text = format!(
        "{} retained interactive session(s) in this native home.\n",
        report.sessions.len()
    );
    for row in &report.sessions {
        let kind = if row.has_exec {
            "exec recorded"
        } else {
            "intent only"
        };
        writeln!(
            text,
            "{} run={} session={} {kind}",
            row.service, row.run, row.session
        )
        .unwrap();
    }
    if !report.sessions.is_empty() {
        text.push_str("Run hack exec-sessions --reconcile to clear proven exits; otherwise use hack down for the affected project.\n");
    }
    if report.reconciled == Some(false) {
        text.push_str("Reconciliation was incomplete; the listing above reflects the evidence that remains.\n");
    }
    Ok(text)
}

pub(super) fn run(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["reconcile", "json", "no-interactive"]) {
        return None;
    }
    let json = cmd.flag("json");
    let runtime = crate::standard::machine_runtime(cmd, exe)?;
    if runtime.is_none() && config::current_engine()? != Engine::Native {
        return Some(output::closed(
            json,
            "exec-sessions requires the native candidate CLI and its selected native home.",
        ));
    }
    if let Err(message) = settings::activated_cli_home() {
        return Some(output::failure(json, "E_CONFIG_INVALID", message));
    }
    if let Some(message) = platform_refusal() {
        return Some(output::failure(json, "E_UNSUPPORTED_PLATFORM", &message));
    }
    if let Err(message) = runtime_settings() {
        return Some(output::failure(json, "E_CONFIG_INVALID", message));
    }
    standard_transport()?;
    let home = selected_home()?;
    let path = match runtime {
        Some(path) => path,
        None => bundled(exe)?,
    };
    let pin = RuntimeFile::open(&path)?;
    let signals = QuitSignals::listen().ok()?;
    pin.check(&path)?;
    let result = request(&path, &home, cmd.flag("reconcile"), &signals.status);
    if let Some(exit) = interrupted_exit(&signals.status) {
        return Some(Ok(exit));
    }
    if pin.check(&path).is_none() {
        return Some(output::closed(json, UNCONFIRMED));
    }
    Some(match result {
        Err(message) => output::closed(json, &message),
        Ok(report) => render(&report, json)
            .and_then(|text| output::text(&text))
            .map(|()| {
                if report.reconciled == Some(false) {
                    ExitCode::FAILURE
                } else {
                    ExitCode::SUCCESS
                }
            }),
    })
}
