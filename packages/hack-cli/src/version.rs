use crate::{cli::VERSION, output};
use serde::Serialize;
use std::{env, io, path::Path};

#[derive(Serialize)]
struct Version<'a> {
    version: &'a str,
    channel: &'static str,
    install_kind: &'static str,
    binary_path: &'a str,
    backend: &'static str,
    schema: &'static str,
}

// Match the update observer, including kegs below a relocated prefix.
// Otherwise "version" could recommend a standalone update to a managed keg.
pub(crate) fn homebrew(path: &str) -> bool {
    ["/opt/homebrew", "/usr/local"].iter().any(|prefix| {
        path.ends_with(&format!("{prefix}/bin/hack"))
            || path.contains(&format!("{prefix}/Cellar/hack/"))
            || path.contains(&format!("{prefix}/opt/hack/"))
    }) || [
        "/.linuxbrew/bin/hack",
        "/.linuxbrew/Cellar/hack/",
        "/.linuxbrew/opt/hack/",
    ]
    .iter()
    .any(|marker| path.contains(marker))
}

pub(crate) fn channel(version: &str) -> &'static str {
    if version.contains("-next.") {
        "next"
    } else if version.contains('-') {
        "prerelease"
    } else {
        "stable"
    }
}

pub fn print(exe: &Path, json: bool) -> io::Result<()> {
    let version = VERSION;
    if !json {
        return output::text(&format!("hack v{version}"));
    }
    // A slim install's public executable is the adjacent asset wrapper.
    // It is also the path used by the companion and the self-updater.
    let wrapper = exe.with_file_name("hack");
    let slim = exe.file_name().is_some_and(|name| name == "hack-real")
        && wrapper.symlink_metadata().is_ok_and(|m| m.is_file())
        && exe
            .with_file_name("hack-cli-compat")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file());
    let path = if slim { wrapper.as_path() } else { exe }.to_string_lossy();
    output::result(Version {
        version,
        channel: channel(version),
        install_kind: if homebrew(&path) {
            "homebrew"
        } else {
            "standalone"
        },
        binary_path: &path,
        backend: if crate::settings::pending_candidate()
            || env::var("HACK_RUNTIME_BACKEND").as_deref() == Ok("native")
        {
            "native"
        } else {
            "compose"
        },
        schema: "hack.version.v1",
    })
}
