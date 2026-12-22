//! Identify who maintains the selected installation. Only the two
//! release programs next to the running executable qualify for repair.
pub(crate) mod candidate;
use crate::{host::Program, process::Task, settings};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicUsize,
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Install {
    Missing,
    Standalone,
    Symlink,
    Homebrew,
    Wrapper,
}

impl Install {
    pub fn name(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Standalone => "standalone",
            Self::Homebrew => "homebrew",
            Self::Symlink => "symlink",
            Self::Wrapper => "dev-wrapper",
        }
    }
}

fn brew(path: &Path) -> bool {
    let path = path.to_string_lossy();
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
    .any(|part| path.contains(part))
}

fn wrapper(path: &Path) -> io::Result<bool> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Ok(false);
    }
    let mut data = Vec::new();
    file.take(64 * 1024).read_to_end(&mut data)?;
    Ok(data.starts_with(b"#!")
        && String::from_utf8_lossy(&data).contains("hack-cli local-dev shim"))
}

pub(crate) fn detect(path: &Path) -> Install {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Install::Missing;
    };
    if meta.is_symlink() {
        let linked = fs::read_link(path)
            .ok()
            .and_then(|p| settings::absolute(&path.parent()?.join(p)));
        return if brew(path) || linked.as_deref().is_some_and(brew) {
            Install::Homebrew
        } else {
            Install::Symlink
        };
    }
    if brew(path) {
        Install::Homebrew
    } else if meta.is_file() && wrapper(path).unwrap_or(false) {
        Install::Wrapper
    } else {
        Install::Standalone
    }
}

#[derive(Debug)]
pub(crate) struct Problem {
    pub(crate) name: &'static str,
    path: PathBuf,
    reason: &'static str,
    untrusted: bool,
}

pub(crate) const COMPILER: &str = "hack-config-compiler";
pub(crate) const SUPERVISOR: &str = "hack-lifecycle-supervisor";

pub(crate) fn matches(name: &str, out: &[u8]) -> bool {
    match name {
        COMPILER => serde_json::from_slice::<serde_json::Value>(out).is_ok_and(|v| {
            ["transport_version", "authored_version", "plan_version"]
                .iter()
                .all(|&field| v[field].as_f64() == Some(1.0))
        }),
        SUPERVISOR => std::str::from_utf8(out)
            .is_ok_and(|v| settings::trim(v) == hack_lifecycle_supervisor::VERSION),
        _ => false,
    }
}

fn inspect(exe: &Path, name: &'static str, signal: &AtomicUsize) -> Result<(), Problem> {
    let path = exe.with_file_name(name);
    let problem = |reason, untrusted| Problem {
        name,
        path: path.clone(),
        reason,
        untrusted,
    };
    let file = fs::symlink_metadata(&path).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            problem("missing beside hack", false)
        } else {
            problem("cannot be inspected safely", true)
        }
    })?;
    if !file.is_file() {
        return Err(problem(
            "must be a regular file beside hack (symlinks are refused)",
            true,
        ));
    }
    let current = fs::metadata(exe).map_err(|_| problem("cannot be inspected safely", true))?;
    // SAFETY: getuid reads the current process's real uid and takes no pointers.
    let uid = unsafe { libc::getuid() };
    if ![0, uid, current.uid()].contains(&file.uid()) {
        return Err(problem(
            "not owned by the current user, root, or the hack binary owner",
            true,
        ));
    }
    if file.mode() & 0o022 != 0 {
        return Err(problem("writable by group or other users", true));
    }
    if (file.dev(), file.ino()) == (current.dev(), current.ino()) {
        return Err(problem("cannot be inspected safely", true));
    }
    if Program::canonical(&path).is_none() {
        return Err(problem("not executable", false));
    }
    let verb = if name == COMPILER {
        "--protocol"
    } else {
        "--version"
    };
    let out = Task::capture_bounded(
        Command::new(&path).current_dir("/").env_clear().arg(verb),
        &[],
        signal,
        Duration::from_secs(5),
        65536,
        65536,
    )
    .ok()
    .filter(|o| o.status.success())
    .ok_or_else(|| problem("handshake failed or timed out", false))?;
    if !matches(name, &out.stdout) {
        return Err(problem("handshake does not match this CLI", false));
    }
    Ok(())
}

pub(crate) fn companions(exe: &Path, signal: &AtomicUsize) -> Vec<Problem> {
    [COMPILER, SUPERVISOR]
        .into_iter()
        .filter_map(|n| inspect(exe, n, signal).err())
        .collect()
}

pub(crate) fn guidance(kind: Install, problems: &[Problem], cli: &str) -> (String, bool) {
    let details = problems
        .iter()
        .map(|p| format!("{} ({})", p.name, p.reason))
        .collect::<Vec<_>>()
        .join(", ");
    let prefix = format!("Required companion binaries are missing or incompatible: {details}.");
    let fix = match kind {
        Install::Homebrew => format!(
            "{prefix} Reinstall via Homebrew: brew update && brew reinstall hack-dance/tap/hack"
        ),
        Install::Wrapper => format!(
            "{prefix} Rebuild them from the repo (bun run build:config-compiler && bun run build:lifecycle-supervisor) or install a release build with hack-install.sh."
        ),
        Install::Symlink => {
            format!("{prefix} Reinstall from a verified release archive with hack-install.sh.")
        }
        _ => {
            let paths = problems
                .iter()
                .filter(|p| p.untrusted)
                .map(|p| p.path.to_string_lossy().into_owned())
                .collect::<Vec<_>>();
            if paths.is_empty() {
                return (
                    format!(
                        "{prefix} Published v4.3.0/v4.3.1 updaters copy hack, assets/, and binaries/ only. Run `{cli} update --repair` to reinstall verified release binaries and assets, or reinstall with hack-install.sh."
                    ),
                    true,
                );
            }
            format!(
                "Required companion binaries cannot be trusted: {details}. Remove or fix the untrusted path(s) ({}) first, then run `{cli} update --repair` or reinstall with hack-install.sh.",
                paths.join(", ")
            )
        }
    };
    (fix, false)
}
