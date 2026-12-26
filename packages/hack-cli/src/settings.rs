//! Resolve paths for operations that do not select a project. A launcher's
//! receipt may select a different home for project commands. Never flatten a
//! pending selection into an environment override shared with child processes.
use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

/// Doctor paths stay relative to the project, then home. Never render
/// control sequences from file names or configured paths.
pub(crate) fn display_path(project: &Path, path: &Path) -> String {
    let shown = if let Ok(rel) = path.strip_prefix(project)
        && !rel.as_os_str().is_empty()
    {
        rel.to_owned()
    } else if let Some(home) = env::var_os("HOME")
        && let Ok(rel) = path.strip_prefix(home)
        && !rel.as_os_str().is_empty()
    {
        Path::new("~").join(rel)
    } else {
        path.to_owned()
    };
    crate::output::label(&shown.to_string_lossy())
}

/// Match ECMAScript String.trim in the project configuration reader.
pub fn trim(value: &str) -> &str {
    value.trim_matches(space)
}

pub(crate) fn space(c: char) -> bool {
    c == '\u{feff}' || (c != '\u{85}' && c.is_whitespace())
}

/// None means that the selected handler must preserve this non-Unicode value
/// for the existing OS argument/environment path. Empty is a missing override.
pub fn var(name: &str) -> Option<String> {
    match env::var(name) {
        Ok(s) => Some(trim(&s).to_owned()),
        Err(env::VarError::NotPresent) => Some(String::new()),
        Err(_) => None,
    }
}

/// Debug output is independent of handler selection.
pub fn debug() -> Option<bool> {
    Some(matches!(
        var("HACK_DEBUG")?.to_ascii_lowercase().as_str(),
        "1" | "yes" | "true" | "on"
    ))
}

/// Match the terminal opt-out shared by prompts, log follow and exec.
/// Read it once at the OS boundary so parsing stays independent of the host.
pub fn non_interactive() -> Option<bool> {
    Some(matches!(
        var("HACK_NO_INTERACTIVE")?.to_ascii_lowercase().as_str(),
        "1" | "yes" | "true" | "on"
    ))
}

pub fn color() -> Option<bool> {
    use std::io::IsTerminal;
    Some(io::stdout().is_terminal() && color_allowed()?)
}

pub fn color_allowed() -> Option<bool> {
    Some(
        var("NO_COLOR")?.is_empty()
            && !matches!(
                var("HACK_NO_COLOR")?.to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            ),
    )
}

/// Match path.resolve without following links or requiring the target to exist.
pub fn absolute(base: &Path) -> Option<PathBuf> {
    let raw = if base.is_absolute() {
        base.to_owned()
    } else {
        env::current_dir().ok()?.join(base)
    };
    let mut result = PathBuf::new();
    for part in raw.components() {
        match part {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => (),
            _ => result.push(part.as_os_str()),
        }
    }
    let path = result.to_str()?;
    (!path.chars().any(char::is_control)).then_some(result)
}

pub fn home() -> Option<PathBuf> {
    let selected = var("HACK_HOME")?;
    let path = if selected.is_empty() {
        PathBuf::from(var("HOME")?).join(".hack")
    } else {
        PathBuf::from(selected)
    };
    path.is_absolute().then_some(path)
}

pub fn native_home() -> Option<PathBuf> {
    let selected = var("HACK_NATIVE_HOME")?;
    if selected.is_empty() {
        return Some(home()?.join("native-runtime"));
    }
    let path = PathBuf::from(selected);
    path.is_absolute().then_some(path)
}

pub(crate) fn cli_home_error() -> Option<&'static str> {
    let path = var("HACK_HOME")?;
    (!path.is_empty() && !Path::new(&path).is_absolute())
        .then_some("HACK_HOME must be an absolute path.")
}

/// Direct bundle launches select a native home before running even a
/// stdin-only command. An explicit native home takes precedence. The
/// channel launcher supplies its own pair, checked by activated_cli_home.
pub(crate) fn candidate_home_error() -> Option<&'static str> {
    if !pending_candidate() || env::var_os("HACK_CANDIDATE_NATIVE_HOME").is_some() {
        return None;
    }
    let path = var("HACK_NATIVE_HOME")?;
    if path.is_empty() {
        return cli_home_error();
    }
    (!Path::new(&path).is_absolute()).then_some("HACK_NATIVE_HOME must be an absolute path.")
}

pub fn pending_candidate() -> bool {
    env::var("HACK_CANDIDATE_DEFAULT").as_deref() == Ok("native")
        && env::var_os("HACK_CANDIDATE_ENTRYPOINT").is_some_and(|v| !v.is_empty())
        && env::var_os("HACK_RUNTIME_BACKEND").is_none_or(|v| v.is_empty() || v == "native")
}

pub fn valid_candidate() -> bool {
    if !pending_candidate() {
        return true;
    }
    let binary = env::var_os("HACK_NATIVE_BINARY");
    let cli = env::var_os("HACK_CANDIDATE_CLI_HOME");
    let native = env::var_os("HACK_CANDIDATE_NATIVE_HOME");
    binary.is_some_and(|b| Path::new(&b).is_absolute())
        && match (cli, native) {
            (None, None) => true,
            (Some(c), Some(n)) => Path::new(&c).is_absolute() && Path::new(&n).is_absolute(),
            _ => false,
        }
}

/// A pending launcher selects its CLI home only on the native path. Call
/// after engine selection and before project discovery. Keep this explicit
/// so deferring to another owner preserves the entire launch envelope.
pub fn activated_cli_home() -> Result<Option<PathBuf>, &'static str> {
    if !pending_candidate() {
        return Ok(None);
    }
    if let Some(expected) = env::var_os("HACK_CANDIDATE_NATIVE_HOME") {
        let actual = var("HACK_NATIVE_HOME").ok_or("Invalid candidate home selection.")?;
        if !actual.is_empty() && std::ffi::OsStr::new(&actual) != expected {
            return Err(
                "hack-next requires its receipt-owned native home. Use the bundle launcher for a custom HACK_NATIVE_HOME.",
            );
        }
    }
    Ok(env::var_os("HACK_CANDIDATE_CLI_HOME").map(PathBuf::from))
}

pub fn config_path() -> Option<PathBuf> {
    let selected = var("HACK_GLOBAL_CONFIG_PATH")?;
    if selected.is_empty() {
        Some(home()?.join("hack.config.json"))
    } else {
        Some(PathBuf::from(selected))
    }
}

/// An attacker-controlled FIFO must not turn a read-only command into a wait.
/// Recheck after opening and cap the read even if the file grows under us.
pub fn read_regular(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    with_regular(path, limit as u64, |file, len| {
        let mut bytes = Vec::new();
        file.take(len + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != len {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(bytes)
    })
}

/// Hold one descriptor and recheck both it and the name before returning
/// the snapshot. The reader must not emit output before the final check.
pub(crate) fn with_regular<T>(
    path: &Path,
    limit: u64,
    read: impl FnOnce(&fs::File, u64) -> io::Result<T>,
) -> io::Result<T> {
    let check = |m: fs::Metadata| {
        if !m.is_file() || m.len() > limit {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        Ok(())
    };
    let named = path.symlink_metadata()?;
    let stamp = |m: &fs::Metadata| (m.dev(), m.ino(), m.ctime(), m.ctime_nsec(), m.len());
    let expected = stamp(&named);
    check(named)?;
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_NOFOLLOW)
        .open(path)?;
    let opened = f.metadata()?;
    if stamp(&opened) != expected {
        return Err(io::ErrorKind::InvalidData.into());
    }
    check(opened)?;
    let value = read(&f, expected.4)?;
    if stamp(&f.metadata()?) != expected || stamp(&path.symlink_metadata()?) != expected {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    Ok(value)
}

pub(crate) fn valid_profiles(profiles: &[String]) -> Option<()> {
    (profiles.len() <= 64
        && profiles
            .iter()
            .all(|s| (1..=256).contains(&s.len()) && !s.chars().any(char::is_control))
        && serde_json::to_vec(profiles).ok()?.len() <= 4096)
        .then_some(())
}
pub(crate) fn valid_overlay_name(value: &str) -> bool {
    value.len() <= 128
        && value.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_whitespace_matches_existing_config_files() {
        assert_eq!(trim("\u{feff} /absolute path \t"), "/absolute path");
        assert_eq!(trim("\u{85} /a "), "\u{85} /a");
    }
    #[test]
    fn bounded_reads_refuse_non_files_and_overflow() {
        assert_eq!(
            read_regular(Path::new("/dev/null"), 4096)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            read_regular(Path::new("Cargo.toml"), 1).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
    #[test]
    fn a_replaced_name_invalidates_an_open_snapshot() {
        let dir = env::temp_dir().join(format!("hack-read-snapshot-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let name = dir.join("current");
        let replacement = dir.join("replacement");
        fs::write(&name, "old").unwrap();
        fs::write(&replacement, "new").unwrap();
        let result = with_regular(&name, 3, |file, _| {
            fs::rename(&replacement, &name)?;
            io::read_to_string(file)
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(read_regular(&name, 3).unwrap(), b"new");
        fs::remove_file(name).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
