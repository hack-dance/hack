//! Inspect using the linked runtime, before any filesystem or network effect.
//! Installation uses the signed sibling in a minimal process environment.
//! Once it starts, only that process can report whether it finished.
mod consent;
use super::*;
use crate::{
    launcher,
    process::{Kind, QuitSignals, Task},
};
use hack_runtime_core::provider::setup::{self, Inspection, InstallationState as State};
use serde_json::Value;
use std::{
    io::Write,
    os::unix::process::{CommandExt, ExitStatusExt},
    process::Command,
    sync::atomic::Ordering,
    thread,
    time::Duration,
};

struct Options<'a> {
    offline: Option<(&'a str, &'a str, Option<&'a str>)>,
    accept: bool,
    json: bool,
}

impl<'a> Options<'a> {
    fn parse(cmd: &'a Invocation) -> Result<Self, &'static str> {
        let accept = cmd.flag("accept-downloads");
        let archive = cmd.value("engine-archive");
        let network = cmd.value("network-tools-directory");
        let builder = cmd.value("builder");
        let offline = match (archive, network, builder) {
            (None, None, None) => None,
            (Some(a), Some(n), b) if !accept && !a.is_empty() && !n.is_empty() => {
                Some((a, n, b.filter(|s| !s.is_empty())))
            }
            _ => {
                return Err(
                    "Offline setup needs --engine-archive and --network-tools-directory together, without --accept-downloads; --builder adds the pinned image builder file to them.",
                );
            }
        };
        Ok(Self {
            offline,
            accept,
            json: cmd.flag("json"),
        })
    }

    fn installer(&self, binary: &Path, home: &Path) -> Command {
        let mut command = child(binary, home);
        command
            .env("HACK_NO_INTERACTIVE", "1")
            .env("HACK_NATIVE_HOME", home)
            .args(["runtime", "setup", "--no-interactive"]);
        if self.json {
            command.arg("--json");
        }
        if let Some((archive, network, builder)) = self.offline {
            command.args([
                "--engine-archive",
                archive,
                "--network-tools-directory",
                network,
            ]);
            if let Some(path) = builder {
                command.args(["--builder", path]);
            }
        } else if self.accept {
            command.arg("--accept-downloads");
        }
        command
    }
}

/// Preserve the actual launcher in both diagnostics and startup failures.
pub(crate) fn guidance(exe: &Path, state: State) -> Option<String> {
    use State::*;
    let launcher = launcher::launcher_name(exe)?;
    let setup = format!("{} native setup", launcher::quote(&launcher));
    let fresh = || -> Option<String> {
        let runner = if settings::var("HACK_CANDIDATE_ENTRYPOINT")? == "hack-next" {
            launcher::bundle_name(exe)?
        } else {
            launcher.clone()
        };
        Some(format!(
            "HACK_NATIVE_HOME=<new private home> {} native setup",
            launcher::quote(&runner)
        ))
    };
    Some(match state {
        NotSetUp => format!("Native runtime is not set up; run {setup}."),
        PartialResumable => format!("Native runtime setup is incomplete; run {setup} to resume."),
        UpgradeAvailable => format!(
            "This release's native provider is a rebuild of the one this home was set up with; run {setup} to upgrade the home in place (it keeps volumes and project state, and stops the native pool first when no project uses it)."
        ),
        InvalidPreserved => format!(
            "Native runtime files are incomplete or invalid; preserve this home and set up a fresh private one with the bundle's launcher: {}.", fresh()?
        ),
        PinMismatch => format!(
            "Native runtime pins differ from this release; preserve this home for its matching release and set up a fresh private one with the bundle's launcher: {}.", fresh()?
        ),
        UnsafeHome => "Native runtime home is unsafe; select an owned mode-0700 home without symlink components using HACK_NATIVE_HOME.".into(),
        Unavailable => "Native runtime installation could not be inspected; check the selected home's access and retry.".into(),
        UnsupportedHost => "Native runtime requires Apple Silicon macOS.".into(),
        Ready => "Native runtime is set up.".into(),
    })
}

fn preview(home: &Path, inspection: &Inspection, options: &Options<'_>) -> Option<String> {
    use std::fmt::Write;
    if options.offline.is_some() {
        return Some(String::new());
    }
    let upgrade = inspection.state == State::UpgradeAvailable;
    let mut details = String::new();
    for pin in inspection.download_pins(options.accept).ok()? {
        let name = pin.name().ok()?;
        let host = pin.url.strip_prefix("https://")?.split('/').next()?;
        writeln!(
            details,
            "  {name}: {} bytes; source {host}; SHA-256 {}",
            pin.size_bytes, pin.archive_sha256
        )
        .ok()?;
    }
    if details.is_empty() {
        return Some(details);
    }
    let home = home.to_str()?;
    if home.chars().any(char::is_control) {
        return None;
    }
    let upgrade_line = if upgrade {
        "Provider upgrade: this home is upgraded in place; its volumes and project state are kept.\n"
    } else {
        ""
    };
    Some(format!(
        "Native runtime home: {home}\nPinned downloads (verified before preparation):\n{upgrade_line}{details}Private download cache: {home}/.hack-local/setup/downloads\nInstall destination: {home}/.hack-local/providers\n"
    ))
}

/// A zero exit status alone cannot confirm setup. Keep decoding separate
/// from writing so a damaged report is never mistaken for a closed pipe.
fn confirmed(document: &[u8]) -> Option<Value> {
    if document.len() > 64 * 1024 {
        return None;
    }
    let result = serde_json::from_slice::<Value>(document).ok()?;
    if !matches!(
        result["status"].as_str()?,
        "reused" | "installed" | "upgraded"
    ) || !matches!(
        result["builder"].as_str()?,
        "installed" | "reused" | "not_prepared" | "changed"
    ) {
        return None;
    }
    Some(result)
}

fn summary(result: &Value, inspection: &Inspection, launcher: &str) -> io::Result<ExitCode> {
    output::text("Native runtime is set up.")?;
    match result.get("builder").and_then(Value::as_str) {
        Some("not_prepared") => output::text(&format!(
            "The image builder is not installed, so native up cannot build images yet. Run {launcher} native setup --accept-downloads to add it; offline, add --builder <pinned builder file> to the offline setup inputs."
        ))?,
        Some("changed") => {
            let remove = match inspection.builder.as_ref() {
                Some(b) => format!("Remove {} and {} from the native home",b.directory,b.record),
                None => "Remove the image builder's directory and record from .hack-local/providers in the native home".into(),
            };
            output::diagnostic(&format!(
                "WARN: Setup found that the image builder in this native home does not match the pinned release, so image builds are refused until it is replaced. Setup left it as it is. {remove}, then run {launcher} native setup --accept-downloads."
            ));
        }
        _ => (),
    }
    Ok(ExitCode::SUCCESS)
}

// Recorder and installer share the same download consent. In particular, a
// previously ready installation cannot implicitly opt into missing tools.
fn install(
    mut options: Options<'_>,
    home: &Path,
    binary: &Path,
    inspection: &Inspection,
    shown: &str,
    launcher: &str,
    session: Option<consent::Session>,
) -> io::Result<ExitCode> {
    io::stderr().lock().write_all(shown.as_bytes())?;
    let signals = QuitSignals::listen()?;
    if inspection.state != State::Ready && !options.accept && options.offline.is_none() {
        let Some(terminal) = &session else {
            return output::failure(
                options.json,
                "E_INTERACTIVE_REQUIRED",
                if options.json {
                    "Native setup needs download consent; pass --accept-downloads."
                } else {
                    "Interactive input required: Download and prepare these pinned files?. Non-interactive run detected (no TTY, HACK_NO_INTERACTIVE, or --no-interactive). Pass --accept-downloads."
                },
            );
        };
        match consent::confirm(&signals, "Download and prepare these pinned files?") {
            Ok(true) => options.accept = true,
            Ok(false) => {
                output::diagnostic("Pinned downloads declined; no files downloaded or installed.");
                return Ok(ExitCode::FAILURE);
            }
            Err(code) => return Ok(code),
        }
        // Consent covers exactly the preview and the adjacent installer
        // the user saw. Do not run setup against a changed home or release.
        let current = setup::inspect_home(home).ok();
        if !current.is_some_and(|fresh| {
            fresh.state == inspection.state
                && preview(home, &fresh, &options).as_deref() == Some(shown)
        }) || terminal.installer.check(binary).is_none()
        {
            return output::failure(
                false,
                "E_STARTUP_INCOMPLETE",
                "The native setup selection changed during confirmation. Run setup again to review it.",
            );
        }
    }
    if let Some(exit) = crate::process::interrupted_exit(&signals.status) {
        return Ok(exit);
    }
    let mut installer = options.installer(binary, home);
    if options.json {
        // The runtime owns this JSON document, stderr and the exit status.
        // Replacing the process also delivers interrupts directly to it.
        let _ = installer.exec();
        return output::failure(
            true,
            "E_STARTUP_INCOMPLETE",
            "Could not start the native installer.",
        );
    }
    let result = run_installer(installer, inspection, launcher, &signals)?;
    if result == ExitCode::SUCCESS
        && let Some(terminal) = session
    {
        return terminal.offer(&signals);
    }
    Ok(result)
}

fn run_installer(
    mut installer: Command,
    inspection: &Inspection,
    launcher: &str,
    signals: &QuitSignals,
) -> io::Result<ExitCode> {
    let mut task = match Task::start(&mut installer, Kind::Install) {
        Ok(task) => task,
        Err(_) => {
            return output::failure(
                false,
                "E_STARTUP_INCOMPLETE",
                "Could not start the native installer.",
            );
        }
    };
    let mut canceled = None;
    loop {
        let signal = signals.status.swap(0, Ordering::Relaxed);
        if signal != 0 {
            canceled = Some(ExitCode::from(128 + signal as u8));
            task.signal_owned_group(signal as i32);
        }
        let finished = task.poll(|stderr, line| {
            if stderr {
                let _ = writeln!(io::stderr().lock(), "{}", String::from_utf8_lossy(line));
            }
        })?;
        if let Some(ok) = finished {
            if let Some(exit) = canceled {
                return Ok(exit);
            }
            if let Some(status) = task.exit_status()
                && !status.success()
            {
                let code = status
                    .code()
                    .or_else(|| status.signal().map(|s| 128 + s))
                    .unwrap_or(1);
                return Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)));
            }
            if ok && let Some(result) = task.document().and_then(confirmed) {
                return summary(&result, inspection, launcher);
            }
            return output::failure(
                false,
                "E_STARTUP_INCOMPLETE",
                "Could not confirm the native setup result. No request was replayed.",
            );
        }
        thread::sleep(Duration::from_millis(10));
    }
}

pub(super) fn run(
    cmd: &Invocation,
    exe: &Path,
    home: &Path,
    binary: &Path,
) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "json",
        "no-interactive",
        "engine-archive",
        "network-tools-directory",
        "builder",
        "accept-downloads",
    ]) {
        return None;
    }
    let options = match Options::parse(cmd) {
        Ok(o) => o,
        Err(message) => return Some(output::failure(cmd.flag("json"), "E_USAGE", message)),
    };
    let launcher = launcher::display_name(exe)?;
    if let Err(message) = runtime_settings() {
        return Some(output::failure(options.json, "E_CONFIG_INVALID", message));
    }
    let inspection = setup::inspect_home(home).ok()?;
    if !matches!(
        inspection.state,
        State::Ready | State::NotSetUp | State::PartialResumable | State::UpgradeAvailable
    ) {
        return Some(output::with_detail(
            options.json,
            "E_STARTUP_INCOMPLETE",
            &guidance(exe, inspection.state)?,
            serde_json::json!({"runtime_setup":inspection.state,"native_code":inspection.code}),
        ));
    }
    let text = preview(home, &inspection, &options)?;
    // Only transfer unsupported selections before the first prompt or
    // installer request. Never re-enter the command to offer a grant.
    let session = if !options.json && crate::prompt::available(cmd)? {
        Some(consent::Session::select(binary)?)
    } else {
        None
    };
    Some(install(
        options,
        home,
        binary,
        &inspection,
        &text,
        &launcher,
        session,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::CLI;

    #[test]
    fn a_summary_requires_a_complete_known_result() {
        for document in [
            "",
            "not json",
            "[]",
            "{}",
            r#"{"status":"installed"}"#,
            r#"{"status":"failed","builder":"installed"}"#,
            r#"{"status":"installed","builder":"changed""#,
        ] {
            assert!(confirmed(document.as_bytes()).is_none());
        }
        let good = br#"{"status":"reused","builder":"changed","files":[],"probe":{}}"#;
        assert_eq!(confirmed(good).unwrap()["builder"], "changed");
        let mut oversized = good.to_vec();
        oversized.resize(64 * 1024 + 1, b' ');
        assert!(confirmed(&oversized).is_none());
    }

    #[test]
    fn offline_and_online_setup_cannot_mix_and_no_ambient_secrets_are_forwarded() {
        let entry = |args: &[&str]| {
            let cmd = CLI
                .parse(
                    &["native", "setup"]
                        .into_iter()
                        .chain(args.iter().copied())
                        .map(Into::into)
                        .collect::<Vec<_>>(),
                )
                .unwrap();
            Options::parse(&cmd)
                .ok()
                .map(|o| o.installer(Path::new("/fixture/native"), Path::new("/fixture/home")))
        };
        assert!(entry(&["--builder", "/build"]).is_none());
        assert!(entry(&["--engine-archive", "/engine"]).is_none());
        assert!(
            entry(&[
                "--engine-archive",
                "/engine",
                "--network-tools-directory",
                "/tools",
                "--accept-downloads"
            ])
            .is_none()
        );
        let offline = entry(&[
            "--engine-archive",
            "/engine path",
            "--network-tools-directory",
            "/tools",
            "--builder",
            "/image",
            "--json",
        ])
        .unwrap();
        assert_eq!(
            offline.get_args().collect::<Vec<_>>(),
            [
                "--candidate-root",
                "/fixture/home",
                "runtime",
                "setup",
                "--no-interactive",
                "--json",
                "--engine-archive",
                "/engine path",
                "--network-tools-directory",
                "/tools",
                "--builder",
                "/image"
            ]
        );
        assert!(offline.get_envs().all(|(key, _)| matches!(
            key.to_str(),
            Some(
                "PATH"
                    | "HOME"
                    | "TMPDIR"
                    | "USER"
                    | "LOGNAME"
                    | "HACK_NO_INTERACTIVE"
                    | "HACK_NATIVE_HOME"
            )
        )));
        let online = entry(&["--accept-downloads"]).unwrap();
        assert!(online.get_args().any(|arg| arg == "--accept-downloads"));
        let reuse = entry(&[]).unwrap();
        assert!(!reuse.get_args().any(|arg| arg == "--accept-downloads"));
    }

    #[test]
    fn the_consent_preview_only_lists_pinned_downloads_for_this_operation() {
        let (_fixture, _, root) = crate::saved::direct::tests::fixture();
        let home = root.join("absent");
        let mut check = setup::inspect_home(&home).unwrap();
        let mut options = Options {
            accept: false,
            offline: None,
            json: false,
        };
        let buildx = setup::builder_pin().unwrap();
        assert_eq!(check.builder.as_ref().unwrap().file, buildx.name().unwrap());
        check.state = State::Ready;
        assert_eq!(preview(&home, &check, &options).unwrap(), "");
        check.state = State::NotSetUp;
        let fresh = preview(&home, &check, &options).unwrap();
        for pin in &check.pins {
            assert!(fresh.contains(pin.name().unwrap()));
            assert!(fresh.contains(&pin.archive_sha256));
        }
        options.offline = Some(("engine", "network", None));
        for state in [State::Ready, State::NotSetUp, State::UpgradeAvailable] {
            check.state = state;
            assert_eq!(preview(&home, &check, &options).unwrap(), "");
        }
        options.offline = None;
        options.accept = true;
        for missing in [true, false] {
            if !missing {
                check.builder = None;
            }
            for state in [State::Ready, State::UpgradeAvailable] {
                check.state = state;
                let text = preview(&home, &check, &options).unwrap();
                let upgrade = state == State::UpgradeAvailable;
                assert_eq!(text.contains("upgraded in place"), upgrade);
                for (i, pin) in check.pins.iter().enumerate() {
                    let name = pin.name().unwrap();
                    let expected = (upgrade && i == 0)
                        || name.starts_with("caddy_")
                        || name.starts_with("buildkit-")
                        || (missing && pin.url == buildx.url);
                    assert_eq!(text.contains(name), expected, "{name}");
                    assert_eq!(text.contains(&pin.archive_sha256), expected, "{name}");
                }
            }
        }
        assert!(!home.exists());
    }
}
