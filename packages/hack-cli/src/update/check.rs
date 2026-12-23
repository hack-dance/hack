//! A check can inspect the two adjacent helpers. No handshake runs on a
//! plain availability observation or when a newer version is available.
use super::{
    Invocation, VERSION, output, refuse,
    release::{self, Target},
    visible,
};
use super::{install, receipt};
use crate::prompt;
use crate::{
    installation::{self, Install},
    process::QuitSignals,
    settings,
};
use serde::Serialize;
use std::{
    ffi::CString,
    io,
    path::{Path, PathBuf},
    process::ExitCode,
};

fn writable(path: &Path) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    // SAFETY: the name has a terminating NUL and remains live during access.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

fn assets(exe: &Path) -> Option<PathBuf> {
    let path = settings::var("HACK_ASSETS_DIR")?;
    if !path.is_empty() {
        return settings::absolute(Path::new(&path));
    }
    if crate::launcher::archive_entry(exe) {
        return settings::absolute(&exe.with_file_name("assets"));
    }
    settings::absolute(&settings::home()?.join("assets"))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Status<'a> {
    ok: bool,
    current: &'static str,
    pub latest: String,
    pub update_available: bool,
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repair_needed: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing_companions: Vec<&'static str>,
    target: Target,
    pub binary_path: &'a Path,
    pub assets_dir: PathBuf,
}

pub(super) fn run(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    let machine = cmd.flag("json");
    let Some(target) = Target::current() else {
        return Some(refuse(
            machine,
            format!(
                "Unsupported platform/arch: {}/{}",
                std::env::consts::OS,
                std::env::consts::ARCH
            ),
        ));
    };
    let repair = cmd.flag("repair");
    if !writable(exe) || !exe.parent().is_some_and(writable) {
        return Some(refuse(
            machine,
            format!(
                "Refusing to self-update because the current hack binary or its directory is not writable:\n  {}\n\nReinstall hack with the release installer script and ensure it is on your PATH, then re-run.",
                visible(exe)
            ),
        ));
    }
    let Some(dir) = assets(exe) else {
        return Some(refuse(
            machine,
            "Cannot resolve the update assets directory. Check HACK_ASSETS_DIR and HACK_HOME."
                .into(),
        ));
    };
    let signals = match QuitSignals::listen() {
        Ok(s) => s,
        Err(e) => return Some(Err(e)),
    };
    let expected = match install::Stamp::file(exe) {
        Ok(file) => file,
        Err(err) => return Some(refuse(machine, err.message)),
    };
    let release = match release::resolve(target, cmd.value("tag"), repair) {
        Ok(r) => r,
        Err(error) => return Some(refuse(machine, error)),
    };
    let mut missing = vec![];
    let mut guidance = None;
    let inspect = !release.available || (repair && cmd.flag("check"));
    if inspect {
        let problems = installation::companions(exe, &signals.status);
        if let Some(code) = crate::process::interrupted_exit(&signals.status) {
            return Some(Ok(code));
        }
        if !problems.is_empty() {
            missing = problems.iter().map(|p| p.name).collect();
            guidance = Some(installation::guidance(Install::Standalone, &problems, "hack").0)
        }
    }
    let mut message = if release.available {
        format!("Update available: v{VERSION} -> v{}", release.version)
    } else if release.asset.is_some() {
        format!(
            "Repair available for v{} (reinstall verified binaries and assets)",
            release.version
        )
    } else if let Some(guidance) = guidance {
        format!("Already on v{VERSION}, but {guidance}")
    } else {
        format!("Already up to date (v{VERSION}).")
    };
    let status = Status {
        ok: true,
        current: VERSION,
        latest: release.version,
        update_available: release.available,
        installed: false,
        repair_needed: inspect.then_some(!missing.is_empty()),
        missing_companions: missing,
        target,
        binary_path: exe,
        assets_dir: dir,
    };
    if !cmd.flag("check") {
        if let Some(asset) = release.asset {
            if let Err(error) = asset.digest() {
                return Some(refuse(machine, error));
            }
            let confirmed = if cmd.flag("yes") {
                true
            } else if !prompt::available(cmd).unwrap_or(false) {
                return Some(refuse(
                    machine,
                    "Non-interactive shell; re-run with --yes to apply the update.".into(),
                ));
            } else {
                match prompt::ask(&signals.status, |p| {
                    p.confirm(&format!("{message}. Install now?"), true)
                }) {
                    Ok(accept) => accept,
                    Err(prompt::Error::Canceled) => false,
                    Err(_) => {
                        return Some(refuse(
                            machine,
                            "Could not confirm the update on this terminal.".into(),
                        ));
                    }
                }
            };
            if confirmed {
                return Some(
                    match install::apply(exe, &status.assets_dir, &asset, &signals.status, expected)
                    {
                        Ok(done) => receipt::report(status, done, &signals.status, machine),
                        Err(err) => refuse(machine, err.message),
                    },
                );
            }
            message = "Aborted.".into();
        } else if !status.missing_companions.is_empty() {
            return Some(refuse(machine, message));
        }
    }
    let result = if machine {
        output::json(status)
    } else {
        output::text(&message)
    };
    Some(result.map(|()| ExitCode::SUCCESS))
}
