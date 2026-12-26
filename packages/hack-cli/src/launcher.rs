use std::{
    env,
    ffi::OsString,
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};

/// Commit the selected home before looking up a registration, key or
/// journal or launching a dev runner. Restarting this binary consumes the
/// envelope once without changing the process environment in place.
pub(crate) fn activate_candidate(
    exe: &Path,
    json: bool,
    engine: crate::config::Engine,
) -> Option<io::Result<std::process::ExitCode>> {
    use crate::{native::RuntimeFile, output, settings};
    let pin = RuntimeFile::open(exe)?;
    let mut command = Command::new(exe);
    command
        .args(env::args_os().skip(1))
        .env_remove("HACK_CANDIDATE_DEFAULT")
        .env_remove("HACK_CANDIDATE_CLI_HOME")
        .env_remove("HACK_CANDIDATE_NATIVE_HOME");
    if engine == crate::config::Engine::Compose {
        command
            .env("HACK_RUNTIME_BACKEND", "compose")
            .env_remove("HACK_NATIVE_HOME")
            .env_remove("HACK_NATIVE_BINARY");
    } else {
        command.env("HACK_RUNTIME_BACKEND", "native");
        let cli = match settings::activated_cli_home() {
            Ok(home) => home,
            Err(message) => return Some(output::failure(json, "E_CONFIG_INVALID", message)),
        };
        if let Some(home) = cli {
            command
                .env("HACK_HOME", home)
                .env_remove("HACK_GLOBAL_CONFIG_PATH")
                .env(
                    "HACK_NATIVE_HOME",
                    env::var_os("HACK_CANDIDATE_NATIVE_HOME")?,
                );
        } else {
            command.env("HACK_NATIVE_HOME", settings::native_home()?);
        }
    }
    if pin.check(exe).is_some() {
        let _ = crate::candidate_lease::replace(&mut command);
    }
    Some(output::failure(
        json,
        "E_LIFECYCLE_FAILED",
        "Could not activate the candidate installation. No command ran.",
    ))
}

pub(crate) fn quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&c))
    {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

fn command_name(word: &str, home: Option<&str>) -> String {
    if let Some(prefix) = home.filter(|v| v.starts_with('/'))
        && let Some(path) = word.strip_prefix(prefix.trim_end_matches('/'))
        && !prefix.trim_end_matches('/').is_empty()
        && let Some(relative) = path.strip_prefix('/')
        && relative
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
        && relative
            .split('/')
            .all(|part| !part.is_empty() && part != "..")
    {
        return format!("~/{relative}");
    }
    quote(word)
}

pub(crate) fn channel_launcher(bundle: &Path) -> Option<PathBuf> {
    let versions = bundle.parent()?.parent()?;
    if bundle.file_name()? != "bundle" || versions.file_name()? != "versions" {
        return None;
    }
    let path = versions.parent()?.join("bin/hack-next");
    path.is_file().then_some(path)
}

/// Match the launcher that owns this installation. Never search PATH for a
/// different channel, and never use the project directory as a home.
pub fn display_name(exe: &Path) -> Option<String> {
    Some(command_name(
        &launcher_name(exe)?,
        env::var("HOME").ok().as_deref(),
    ))
}

/// The native setup guidance quotes the entire launcher path, including HOME.
pub(crate) fn launcher_name(exe: &Path) -> Option<String> {
    let entry = env::var("HACK_CANDIDATE_ENTRYPOINT");
    let entry = match entry {
        Ok(value) => value,
        Err(env::VarError::NotPresent) => String::new(),
        Err(_) => return None,
    };
    let bundle = exe.parent()?;
    let name = match entry.trim() {
        "" => return Some("hack".to_owned()),
        "hack-next" => channel_launcher(bundle).or_else(|| {
            let home = env::var("HOME").ok()?;
            let base = Path::new(home.trim());
            base.is_absolute()
                .then(|| base.join(".hack-next/bin/hack-next"))
        })?,
        _ => return bundle_name(exe),
    };
    Some(name.to_str()?.to_owned())
}

/// A channel launcher enforces its own runtime home. Guidance for a fresh
/// home must name the corresponding bundle's standalone launcher.
pub(crate) fn bundle_name(exe: &Path) -> Option<String> {
    let launcher = exe.parent()?.join("hack-v5");
    if launcher.is_file() {
        Some(launcher.to_str()?.to_owned())
    } else {
        Some("hack-v5".to_owned())
    }
}

/// Keep terminal guidance on one shell line even if an argument contains a
/// newline. Encoding the entire quoted command preserves trailing newlines.
pub(crate) fn single_line(words: &[&str]) -> String {
    single_line_command(words.iter().map(|w| quote(w)).collect::<Vec<_>>().join(" "))
}
pub(crate) fn single_line_command(command: String) -> String {
    use std::fmt::Write;
    if !command
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return command;
    }
    let mut encoded = String::new();
    for byte in command.bytes() {
        write!(encoded, "\\0{byte:03o}").expect("writing to String");
    }
    format!(r#"sh -c "$(printf '%b' '{encoded}')""#)
}

pub(crate) fn archive_entry(exe: &Path) -> bool {
    exe.ends_with("hack-rust")
}

pub fn companion(exe: &Path) -> PathBuf {
    // A symlink installation may target the unmodified standalone archive.
    // Its hack is the repair-capable entry point for v4 updaters.
    exe.with_file_name(if archive_entry(exe) {
        "hack"
    } else {
        "hack-cli-compat"
    })
}

/// Unported handlers receive the original argv, file descriptors, environment
/// and process identity. There is no retry after a native handler starts.
pub fn compatibility_command(exe: &Path, argv: &[OsString]) -> io::Result<Command> {
    let path = companion(exe);
    let verified = fs::metadata(exe).and_then(|me| {
        let next = fs::symlink_metadata(&path)?;
        if !next.is_file() || (me.dev(), me.ino()) == (next.dev(), next.ino()) {
            return Err(io::Error::other("invalid compatibility executable"));
        }
        Ok(())
    });
    verified?;
    let mut command = Command::new(path);
    command.args(argv);
    Ok(command)
}
// Carry no absolute target or inherited override into the updater.
fn update_entry(command: &mut Command, exe: &Path, updating: bool) {
    if updating && let Some(name) = exe.file_name() {
        command.env("HACK_CLI_UPDATE_ENTRY", name);
    } else {
        command.env_remove("HACK_CLI_UPDATE_ENTRY");
    }
}

pub fn compatibility(exe: &Path, argv: &[OsString], command: Option<&str>) -> io::Error {
    match compatibility_command(exe, argv) {
        Ok(mut cmd) => {
            update_entry(&mut cmd, exe, command == Some("update"));
            // A fallback must inspect the same Compose copy as the Rust
            // selector. A hook's GIT_COMMON_DIR can imply a different branch.
            if command == Some("use") {
                for key in crate::worktree::DISCOVERY_OVERRIDES {
                    cmd.env_remove(key);
                }
            }
            crate::cpu::transfer(&mut cmd);
            crate::candidate_lease::replace(&mut cmd)
        }
        Err(e) => e,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn control_characters_are_quoted_in_a_single_command() {
        let actual = super::single_line(&["hack", "restart", "--path=x\ny"]);
        assert_eq!(actual.lines().count(), 1);
        assert!(actual.contains(r"\0012"));
        assert!(actual.starts_with(r#"sh -c "$(printf '%b' '"#));
        assert_eq!(
            super::single_line(&["hack", "down", "--path=some dir"]),
            "hack down '--path=some dir'"
        );
    }

    use super::*;

    #[test]
    fn update_entry_uses_only_the_physical_basename_and_strips_inherited_overrides() {
        let root = env::temp_dir().join(format!("hack-entry-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        for name in ["hack", "hack-real", "hack-cli"] {
            let target = root.join(name);
            let entry = root.join("entry");
            fs::write(&target, "").unwrap();
            std::os::unix::fs::symlink(&target, &entry).unwrap();
            for updating in [false, true] {
                let mut cmd = Command::new("/bin/sh");
                cmd.env_clear().env("HACK_CLI_UPDATE_ENTRY", "../../other");
                update_entry(&mut cmd, &entry.canonicalize().unwrap(), updating);
                let out = cmd
                    .args(["-c", r#"printf %s "$HACK_CLI_UPDATE_ENTRY""#])
                    .output()
                    .unwrap();
                assert!(out.status.success());
                assert_eq!(out.stdout, if updating { name.as_bytes() } else { b"" });
            }
            fs::remove_file(entry).unwrap();
            fs::remove_file(target).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn launcher_paths_remain_one_shell_word() {
        let home = Some("/tmp/me/");
        assert_eq!(
            command_name("/tmp/me/c/bin/hack-next", home),
            "~/c/bin/hack-next"
        );
        assert_eq!(
            command_name("/tmp/me/bin a/hack-v5", home),
            "'/tmp/me/bin a/hack-v5'"
        );
        assert_eq!(command_name("/tmp/me2/hack-v5", home), "/tmp/me2/hack-v5");
        assert_eq!(
            command_name("/tmp/me/../hack-v5", home),
            "/tmp/me/../hack-v5"
        );
        assert_eq!(
            quote("/Applications/Hack.app/hack-v5"),
            "/Applications/Hack.app/hack-v5"
        );
        assert_eq!(quote("/a b/c'd"), "'/a b/c'\\''d'");
    }
}
