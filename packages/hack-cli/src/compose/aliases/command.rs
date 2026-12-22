//! The management commands work on managed files only. Static config is
//! an input to the Compose override, never copied into a checkout's map.
use super::{FILE, Maps, nonempty};
use crate::{
    cli::Invocation,
    compose::{Compose, run::Generated},
    config,
    output::{self, stream},
    process::{QuitSignals, interrupted_exit},
    project::Project,
    settings,
};
use std::{io, path::Path, process::ExitCode, sync::atomic::AtomicUsize};

const NEXT: &str = "Next: run `hack restart` (or `hack up`) to apply.";

#[derive(PartialEq)]
struct Snapshot {
    project: Project,
    maps: Maps,
}

impl Snapshot {
    fn read(cmd: &Invocation, signal: &AtomicUsize) -> Option<Self> {
        let start = Path::new(cmd.value("path").and_then(nonempty).unwrap_or("."));
        let project = Project::discover(start, false).ok()?;
        if Project::exact(&project.root, &project.dir)? != project
            || !project
                .dir
                .join("docker-compose.yml")
                .symlink_metadata()
                .ok()?
                .is_file()
        {
            return None;
        }
        let config = Compose::settings(&project, start)?;
        // Set never examines the primary. A local repair must still work
        // when an inherited file cannot be read.
        let primary = if cmd.path == "internal extra-hosts set" {
            None
        } else {
            config::compose_primary(&project, &config, signal)?
        };
        let maps = Maps::read(&project.dir, primary.as_deref())?;
        (project.unchanged() && interrupted_exit(signal).is_none())
            .then_some(Self { project, maps })
    }

    fn check(&self, cmd: &Invocation, signal: &AtomicUsize) -> Option<()> {
        (Self::read(cmd, signal)? == *self).then_some(())
    }

    fn edit(&self, hostname: &str, target: Option<&str>) -> Option<Generated> {
        let mut entries = self.maps.local.entries.clone();
        if let Some(value) = target {
            entries.insert(hostname.to_owned(), Some(value.to_owned()));
        } else if self.maps.primary.is_some() {
            // Hiding even a local-only key keeps a future primary change
            // from silently bringing back the alias.
            entries.insert(hostname.to_owned(), None);
        } else {
            entries.shift_remove(hostname);
        }
        output::object_order(&mut entries);
        let mut text = serde_json::to_string_pretty(&entries).ok()?;
        text.push('\n');
        let file = Generated::prepare(&self.project.dir, c".internal", FILE, text)?;
        (file.previous() == self.maps.local.text.as_deref().map(str::as_bytes)).then_some(file)
    }
}

fn report(message: &str, console: bool, signal: &AtomicUsize) -> io::Result<ExitCode> {
    if console {
        stream::line(
            io::stderr(),
            &format!("SUCCESS: {message}\nINFO: {NEXT}"),
            signal,
        )
    } else {
        stream::line(io::stdout(), &format!("{message}\n{NEXT}"), signal)
    }
}

fn dispatch(cmd: &Invocation, signal: &AtomicUsize) -> Option<io::Result<ExitCode>> {
    let before = Snapshot::read(cmd, signal)?;
    if cmd.path == "internal extra-hosts list" {
        let effective = before.maps.effective(None);
        before.check(cmd, signal)?;
        return Some(if cmd.flag("origins") {
            stream::json(effective, signal)
        } else {
            stream::json(effective.hosts, signal)
        });
    }
    let console = matches!(
        settings::var("HACK_LOGGER")?.to_ascii_lowercase().as_str(),
        "console" | "plain"
    );
    let name = nonempty(cmd.value("@hostname")?)?;
    // A new __proto__ assignment has special semantics on a JS object.
    if name == "__proto__" || name.chars().any(char::is_control) {
        return None;
    }
    let (value, message) = if cmd.path == "internal extra-hosts set" {
        let value = nonempty(cmd.value("@target")?)?;
        if value.chars().any(char::is_control) {
            return None;
        }
        (
            Some(value),
            format!("Set internal extra_hosts: {name} -> {value}"),
        )
    } else {
        if !before.maps.effective(None).hosts.contains_key(name) {
            before.check(cmd, signal)?;
            let warning = format!("WARN: No internal extra_hosts entry for {name}");
            return Some(stream::line(io::stderr(), &warning, signal).map(|_| ExitCode::FAILURE));
        }
        (None, format!("Removed internal extra_hosts: {name}"))
    };
    let mut file = before.edit(name, value)?;
    before.check(cmd, signal)?;
    // From the first directory creation onward a changed source or failed
    // write is terminal. Do not repeat a possibly completed edit.
    let published = file.publish_checked(|| before.check(cmd, signal));
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    if published.is_err() {
        return Some(output::failure(
            false,
            "E_CONFIG_INVALID",
            "Could not safely update internal extra hosts. Check the project and retry.",
        ));
    }
    Some(report(&message, console, signal))
}

pub fn manage(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if settings::pending_candidate()
        || !cmd.only(&["path", "origins", "@hostname", "@target", "no-interactive"])
    {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let result = dispatch(cmd, &signals.status);
    interrupted_exit(&signals.status).map(Ok).or(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::CLI;
    use std::{cell::Cell, fs, os::unix::fs::DirBuilderExt, path::PathBuf, sync::atomic::Ordering};

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_last_moment_change_leaves_the_winner_and_cleans_only_our_stage() {
        for race in ["winner", "directory", "format", "signal"] {
            let root = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(crate::process::uuid().unwrap());
            fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
            let _scratch = Scratch(root.clone());
            let dir = root.join(".hack");
            let internal = dir.join(".internal");
            let moved = root.join("moved");
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&internal)
                .unwrap();
            fs::write(dir.join("docker-compose.yml"), "services: {}").unwrap();
            let cmd = CLI
                .parse(
                    &[
                        "internal",
                        "extra-hosts",
                        "set",
                        "name",
                        "target",
                        "--path",
                        root.to_str().unwrap(),
                    ]
                    .map(std::ffi::OsString::from),
                )
                .unwrap();
            let signal = AtomicUsize::new(0);
            let snapshot = Snapshot::read(&cmd, &signal).unwrap();
            let mut file = snapshot.edit("name", Some("target")).unwrap();
            let checks = Cell::new(0);
            let published = file.publish_checked(|| {
                checks.set(checks.get() + 1);
                if checks.get() == 2 {
                    assert_eq!(fs::read_dir(&internal).unwrap().count(), 1);
                    match race {
                        "winner" => fs::write(internal.join(FILE), r#"{"other":"first"}"#).unwrap(),
                        "directory" => {
                            fs::rename(&internal, &moved).unwrap();
                            fs::create_dir(&internal).unwrap();
                        }
                        "format" => fs::write(dir.join("hack.project.json"), "{}").unwrap(),
                        "signal" => signal.store(libc::SIGTERM as usize, Ordering::Relaxed),
                        _ => unreachable!(),
                    }
                }
                snapshot.check(&cmd, &signal)
            });
            assert!(published.is_err(), "{race}");
            assert_eq!(checks.get(), 2);
            assert_eq!(
                fs::read_dir(&internal).unwrap().count(),
                usize::from(race == "winner")
            );
            if race == "winner" {
                assert_eq!(
                    fs::read(internal.join(FILE)).unwrap(),
                    br#"{"other":"first"}"#
                );
            }
            if race == "directory" {
                assert_eq!(fs::read_dir(moved).unwrap().count(), 0);
            }
        }
    }
}
