//! Report selection in PATH order without executing another installation.
//! Only absolute search directories count. Follow executable links for
//! identity and keep the first spelling for the terminal.
use super::{Finding, VERSION};
use crate::{launcher, settings, version};
use std::io::Read;
use std::{
    collections::BTreeSet,
    env, fs, io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub(super) fn display(path: &Path, user: &Path) -> String {
    if user != Path::new("/")
        && let Ok(suffix) = path.strip_prefix(user)
    {
        return Path::new("~")
            .join(suffix)
            .to_string_lossy()
            .trim_end_matches('/')
            .to_owned();
    }
    path.display().to_string()
}
fn shell(path: &Path, user: &Path) -> String {
    let label = display(path, user);
    if label == "~" {
        return "\"$HOME\"".into();
    }
    if let Some(s) = label.strip_prefix('~')
        && label.starts_with("~/")
    {
        return format!("\"$HOME\"{}", launcher::quote(s));
    }
    launcher::quote(&label)
}

pub(super) fn path(user: &Path, selected: &Path, search: &std::ffi::OsStr) -> Finding {
    let selected_real = selected.canonicalize().ok();
    let mut found = BTreeSet::new();
    let mut first = None;
    let mut entries = vec![];
    let dirs = env::split_paths(search)
        .filter(|p| p.is_absolute())
        .map(|dir| (dir.join("hack"), true))
        .chain([(user.join(".hack/bin/hack"), false)]);
    for (path, in_path) in dirs {
        if !path
            .metadata()
            .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
        {
            continue;
        }
        let Ok(real) = path.canonicalize() else {
            continue;
        };
        if !found.insert(real.clone()) {
            continue;
        }
        let label = display(&path, user);
        if in_path && first.is_none() {
            first = Some((real.clone(), label.clone()))
        }
        let dest = real.to_string_lossy();
        let installation = if version::homebrew(&dest) || version::homebrew(&path.to_string_lossy())
        {
            let tag = dest
                .split_once("/Cellar/hack/")
                .and_then(|(_, suffix)| suffix.split('/').next())
                .map_or(String::new(), |v| format!(" {v}"));
            format!("{label} (Homebrew{tag})")
        } else {
            label
        };
        entries.push(installation);
    }
    let shadow = first
        .as_ref()
        .zip(selected_real)
        .is_some_and(|((path, _), exe)| *path != exe);
    let name = first.map_or_else(|| "none".into(), |(_, label)| label);
    let inventory = if entries.is_empty() {
        "none on PATH".into()
    } else {
        entries.join(", ")
    };
    let detail = if shadow {
        let command = if selected.file_name().is_some_and(|n| n == "hack") {
            format!(
                "export PATH={}:\"$PATH\"",
                shell(selected.parent().unwrap_or(Path::new("/")), user)
            )
        } else {
            format!("invoke {} directly", shell(selected, user))
        };
        format!(
            "PATH selects {name}; the selected Hack {VERSION} is {}. Desktop can use the selected CLI by path. In your shell, {command}. Installs: {inventory}.",
            display(selected, user)
        )
    } else {
        format!("Hack {VERSION}; first hack on PATH: {name}. Installs: {inventory}.")
    };
    Finding::new("install-path", shadow, detail)
}

pub(super) fn capability() -> Finding {
    let has_flag = crate::cli::CLI.doctor_browser_url();
    let compatible = VERSION.starts_with("5.") && has_flag;
    let detail = if compatible {
        format!("Hack {VERSION} supports doctor --browser-url.")
    } else {
        let missing = if has_flag {
            ""
        } else {
            " Missing: --browser-url."
        };
        format!(
            "Desktop needs Hack 5 with doctor --browser-url. This CLI is {VERSION}.{missing} Choose a compatible CLI in Setup or update this install."
        )
    };
    Finding::new("install-capabilities", !compatible, detail)
}

fn legacy(path: &Path, expected: &fs::Metadata) -> io::Result<bool> {
    let mut data = vec![];
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || opened.dev() != expected.dev() || opened.ino() != expected.ino() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    file.take(128 * 1024).read_to_end(&mut data)?;
    let text = String::from_utf8_lossy(&data);
    Ok(text.starts_with("name: hack-dev-proxy\n")
        && text.contains("\n    image: lucaslorentz/caddy-docker-proxy:2.10\n")
        && text.contains("\n      caddy: schemas.hack\n"))
}
pub(super) fn proxy(home: &Path, user: &Path) -> (bool, Finding) {
    let path = home.join("caddy/docker-compose.yml");
    let id = "install-global-stack";
    let result = path.symlink_metadata().and_then(|info| {
        if !info.is_file() {
            return Ok(None);
        }
        legacy(&path, &info).map(Some)
    });
    let name = display(&path, user);
    let detail = match result {
        Ok(Some(true)) => {
            return (
                true,
                Finding::new(
                    id,
                    true,
                    format!(
                        "The global stack in {} uses the v4 proxy layout. Preview hack global install --plan --json. Review host DNS and trust steps, then run global install from the selected CLI.",
                        display(home, user)
                    ),
                ),
            );
        }
        Ok(Some(false)) => Finding::new(id, false, "No v4 proxy layout detected."),
        Ok(None) => Finding::new(
            id,
            true,
            format!("Inspect the global proxy file at {name}. Its layout could not be confirmed."),
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            Finding::new(id, false, "No installed global proxy file.")
        }
        Err(_) => Finding::new(
            id,
            true,
            format!("Could not read the global proxy file at {name}."),
        ),
    };
    (false, detail)
}

fn version_text(text: &str) -> bool {
    let mut parts = text.splitn(3, '.');
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !parts.next().is_some_and(digits) || !parts.next().is_some_and(digits) {
        return false;
    }
    let Some(last) = parts.next() else {
        return false;
    };
    if let Some((patch, suffix)) = last.split_once(['-', '+']) {
        digits(patch)
            && !suffix.is_empty()
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))
    } else {
        digits(last)
    }
}

fn recorded(path: PathBuf) -> Result<Option<String>, ()> {
    let data = match settings::read_regular(&path, 128) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let text = settings::trim(std::str::from_utf8(&data).map_err(|_| ())?);
    version_text(text).then(|| Some(text.to_string())).ok_or(())
}

pub(super) fn marker(home: &Path, user: &Path, legacy: bool, processes: Option<String>) -> Finding {
    let name = display(home, user);
    let (warn, mut detail) = match recorded(home.join(".global-install-version")) {
        Err(()) => (
            true,
            format!(
                "Could not read a valid global setup version from {name}. Inspect the home before running global install."
            ),
        ),
        Ok(None) if !legacy => (
            false,
            "No global setup version record; older installs may not record one.".to_string(),
        ),
        Ok(version) => {
            let (major, note) = version.as_deref().map_or(
                (
                    "4",
                    "The unmarked home contains v4 global setup files".into(),
                ),
                |v| {
                    (
                        v.split('.').next().unwrap_or_default(),
                        format!("Hack {v} last configured this home"),
                    )
                },
            );
            let different = VERSION.split('.').next() != Some(major);
            let action = if different {
                " Preview hack upgrade check --json before migrating this home, or select a separate HACK_HOME."
            } else {
                ""
            };
            (
                different,
                format!("{note} ({name}); selected CLI {VERSION}.{action}"),
            )
        }
    };
    if let Some(text) = processes {
        detail.push(' ');
        detail.push_str(&text)
    }
    Finding::new("install-home-version", warn, detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn marker_syntax_does_not_require_a_semver_release() {
        for v in ["5.0.0", "04.03.2", "5.0.0-next.4+git"] {
            assert!(version_text(v))
        }
        for v in ["", "5", "5.0", "v5.0.0", "5.0.0+", "5.0.0.", "5.0.0\n4.2.1"] {
            assert!(!version_text(v))
        }
    }
    #[test]
    fn home_redaction_requires_a_component_boundary_and_keeps_shell_quoting() {
        let user = Path::new("/home/dev user");
        assert_eq!(display(user, user), "~");
        assert_eq!(
            display(Path::new("/home/dev user1/a"), user),
            "/home/dev user1/a"
        );
        assert_eq!(
            shell(Path::new("/home/dev user/a b"), user),
            "\"$HOME\"'/a b'"
        );
    }
}
