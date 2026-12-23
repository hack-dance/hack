//! Selection precedes any release read. The installed binary may be the
//! only surviving file during repair. Refusals need no companion or PATH.
mod api;
mod check;
mod install;
pub(crate) use install::mutagen::global_install as install_mutagen;
mod observe;
mod post;
mod receipt;
mod release;
use crate::{
    cli::{Invocation, VERSION},
    launcher, output, version,
};
use serde::Serialize;
use std::{env, fmt::Write, io, path::Path, process::ExitCode};

fn visible(path: &Path) -> String {
    let mut result = String::new();
    for c in path.to_string_lossy().chars() {
        if c.is_control() {
            write!(result, "\\x{:02x}", c as u32).expect("write to string");
        } else {
            result.push(c);
        }
    }
    result
}

fn candidate(exe: &Path) -> String {
    if env::var("HACK_CANDIDATE_ENTRYPOINT").is_ok_and(|name| name.trim() == "hack-next")
        && let Some(name) = launcher::launcher_name(exe)
    {
        let upgrade = launcher::single_line(&[&name, "--manager", "upgrade", "--version"]);
        let status = launcher::single_line(&[&name, "--manager", "status"]);
        return format!(
            "Refusing to self-update the opt-in native candidate. Upgrade it through its channel manager: {upgrade} <newer prerelease> ({status} shows the selected version)."
        );
    }
    "Refusing to self-update the opt-in native candidate. Install a separately reviewed candidate bundle to update it.".into()
}

fn refusal(cmd: &Invocation, exe: &Path) -> Option<String> {
    let name = exe.file_name().and_then(|name| name.to_str());
    if name == Some("hack-cli")
        || VERSION.contains('-')
        || env::var_os("HACK_CANDIDATE_ENTRYPOINT").is_some_and(|name| !name.is_empty())
    {
        return Some(candidate(exe));
    }
    if launcher::archive_entry(exe) && !install::archive::installed(exe) {
        return Some(
            "Refusing to self-update a renamed executable or incomplete archive. Reinstall the archive with its original SHA256SUMS beside hack-rust.".into(),
        );
    }
    if !matches!(name, Some("hack" | "hack-real")) && !launcher::archive_entry(exe) {
        return Some(format!(
            "Refusing to self-update a renamed executable: {}. Run the installed hack command instead.",
            visible(exe)
        ));
    }
    if !version::homebrew(&exe.to_string_lossy()) {
        return None;
    }
    let (label, operation) = if cmd.flag("repair") {
        ("Reinstall or upgrade", "reinstall")
    } else {
        ("Upgrade", "upgrade")
    };
    Some(format!(
        "Refusing to self-update because hack is installed via Homebrew.\n  {}\n\n{label} it with:\n  brew update\n  brew {operation} hack-dance/tap/hack",
        visible(exe)
    ))
}

#[derive(Serialize)]
struct Refusal {
    ok: bool,
    error: String,
}

fn refuse(machine: bool, error: String) -> io::Result<ExitCode> {
    if machine {
        output::json(Refusal { ok: false, error })?
    } else {
        output::diagnostic(&error)
    }
    Ok(ExitCode::FAILURE)
}

pub(crate) fn run(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "json",
        "check",
        "repair",
        "observe",
        "yes",
        "tag",
        "no-interactive",
    ]) {
        if launcher::archive_entry(exe) {
            return Some(output::usage(
                cmd.flag("json"),
                "update",
                "Unsupported update option.",
            ));
        }
        return None;
    }
    if cmd.flag("observe") {
        return observe::run(cmd, exe);
    }
    if let Some(error) = refusal(cmd, exe) {
        return Some(refuse(cmd.flag("json"), error));
    }
    check::run(cmd, exe)
}
