//! A no-host foreground owner retains exclusive control over teardown.
//! A stopped pool, dead owner, hook lifecycle or recovery needs the recovery
//! path. No fallback or new connection follows a dispatched request.
mod report;
pub(super) mod transport;

use super::*;
use crate::{
    launcher,
    saved::{Diagnostics, EmptyStore},
};
use hack_runtime_core::provider;
use transport::Budget;

const NOTHING: &str = "Nothing to recover: no native project state is retained for this selection; nothing was changed.";

pub(super) struct Stop<'a> {
    branch: Option<&'a str>,
    json: bool,
    diagnostics: bool,
    color: bool,
    recover: bool,
    timeout: Result<Duration, &'static str>,
}

impl<'a> Stop<'a> {
    pub(super) fn parse(cmd: &'a Invocation) -> Option<Self> {
        if cmd.path != "down"
            || !cmd.only(&[
                "path",
                "project",
                "branch",
                "recover",
                "json",
                "no-interactive",
                "timings",
                "timings-file",
            ])
            || cmd
                .value("branch")
                .is_some_and(|s| s.is_empty() || s.len() > 256 || s.chars().any(char::is_control))
        {
            return None;
        }
        let raw = std::env::var_os("HACK_COMPOSE_STARTUP_TIMEOUT_MS");
        let timeout = super::startup_budget(raw.as_deref());
        let json = cmd.flag("json");
        let logger = settings::var("HACK_LOGGER")?;
        Some(Self {
            branch: cmd.value("branch"),
            color: !json && settings::color()?,
            recover: cmd.flag("recover"),
            timeout,
            json,
            diagnostics: json
                || matches!(logger.to_ascii_lowercase().as_str(), "plain" | "console"),
        })
    }

    pub(super) fn invalid_timeout(&self) -> bool {
        self.timeout.is_err()
    }

    pub(super) fn run(
        self,
        project: &Project,
        home: &Path,
        exe: &Path,
        path: &Path,
        mut timing: timings::Finite,
        unchanged: impl Fn() -> bool,
    ) -> Option<io::Result<ExitCode>> {
        let timeout = match self.timeout {
            Ok(timeout) => timeout,
            Err(message) => {
                return Some(
                    timing.finish(None, true, || output::usage(self.json, "down", message)),
                );
            }
        };
        let diagnostics = Diagnostics::capture(&project.dir)?;
        let began = Instant::now();
        let authored = Authored::from_root(&project.root)?;
        let document: Value =
            serde_json::from_str(authored.text.trim_start_matches('\u{feff}')).ok()?;
        let name = document
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(project.root.file_name()?.to_str()?);
        // Legacy diagnostic retirement can affect more than one branch.
        // Keep its original whole-store proof.
        let empty = if diagnostics.empty() {
            EmptyStore::for_branch(project, home, self.branch)
        } else {
            EmptyStore::select(&project.root, &project.dir, home)
        };
        if let Some(store) = empty {
            if !unchanged() || !authored.unchanged() {
                return None;
            }
            store.check()?;
            diagnostics.check()?;
            // The mapping lookup needs an existing native home. An absent
            // home still admits a read-only empty answer, with no retirement.
            if !diagnostics.empty() && !absent(home) {
                let signals = QuitSignals::listen().ok()?;
                let current = || unchanged() && authored.unchanged() && store.check().is_some();
                diagnostics.retire(|| current() && interrupted_exit(&signals.status).is_none());
                if let Some(code) = interrupted_exit(&signals.status) {
                    return Some(Ok(code));
                }
                if !current() {
                    let message = "Native project state changed while checking for a retained run. No stop was sent.";
                    return Some(timing.finish(Some(&signals.status), true, || {
                        output::failure(self.json, "E_LIFECYCLE_FAILED", message)
                    }));
                }
            }
            return Some(timing.finish(None, false, || self.report(name, began.elapsed(), None)));
        }
        // A refused live connection can still hand off to dead-owner
        // recovery. Leave that path in charge of any pending retirement.
        if self.recover || !diagnostics.empty() {
            return None;
        }
        let launcher = launcher::display_name(exe)?;
        let binary = RuntimeFile::open(path)?;
        let mut candidate = Candidate::discover_installed(home).ok()?;
        candidate.executable = path.to_owned();
        let mut saved = Selection::read(project, home, self.branch, &candidate)?;
        let endpoint = saved.live_stop()?;
        let run = saved.run.as_deref()?;
        let services = report::running(saved.receipt.as_ref()?);

        // This read-only preflight distinguishes a running owner from the
        // stopped-pool and ended-boot cases. Only the former can use this
        // transport. No process-control request or store write has happened.
        let signals = QuitSignals::listen().ok()?;
        let interrupted = || interrupted_exit(&signals.status);
        let result = timing.request(|| {
            bounded_read(&signals.status, Duration::from_secs(30), move || {
                provider::status(&candidate)
            })
        });
        if let Some(code) = interrupted() {
            return Some(Ok(code));
        }
        let Some(result) = result else {
            return Some(timing.finish(Some(&signals.status), true, || {
                output::failure(
                    self.json,
                    "E_LIFECYCLE_FAILED",
                    "Could not confirm the native runtime status. No stop was sent.",
                )
            }));
        };
        let status = result.ok()?;
        if status.phase != "running"
            || status.process_alive != Some(true)
            || !status.live_runs.as_ref()?.iter().any(|name| name == run)
        {
            return None;
        }
        let budget = Budget {
            end: Instant::now() + timeout,
            signal: &signals.status,
        };
        let failure = |timing: timings::Finite| {
            let message = format!(
                "Native project stop is unconfirmed or its ownership changed; selected state is retained. Run {launcher} ps to inspect it. Values omitted. No request was replayed. If its owner was still exiting, run {launcher} down again; if a recovery of this project was cut off, run {launcher} down --recover."
            );
            timing.finish(Some(&signals.status), true, || {
                output::failure(self.json, "E_LIFECYCLE_FAILED", &message)
            })
        };
        let current = || {
            binary.check(path)?;
            saved.check()?;
            diagnostics.check()?;
            (unchanged() && authored.unchanged()).then_some(())?;
            binary.check(path)
        };
        if current().is_none() {
            return Some(failure(timing));
        }
        let stream = budget.connect(endpoint.port());
        if let Some(exit) = interrupted() {
            return Some(Ok(exit));
        }
        let socket = match stream {
            Ok(stream) => stream,
            // A refused connection sent no bytes. Leave the existing
            // authenticated dead-owner recovery path in control.
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused && current().is_some() => {
                return None;
            }
            Err(_) => return Some(failure(timing)),
        };
        let confirmed = current()
            .and_then(|()| budget.stop_generation(socket, &saved, &endpoint))
            .and_then(|()| binary.check(path))
            .filter(|()| project.unchanged() && budget.remaining().is_some());
        if let Some(code) = interrupted() {
            return Some(Ok(code));
        }
        if confirmed.is_none() {
            return Some(failure(timing));
        }
        let timeouts = report::timeouts(home, run, &services);
        Some(timing.finish(Some(&signals.status), false, || {
            self.report(
                name,
                began.elapsed(),
                Some(report::Stopped { services, timeouts }),
            )
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, PermissionsExt, symlink},
    };

    #[test]
    fn absence_is_invalidated_by_new_state_aliases_and_directory_replacement() {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("down-{}", std::process::id()));
        let directory = |p: &Path| fs::DirBuilder::new().mode(0o700).create(p).unwrap();
        directory(&root);
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _scratch = Scratch(root.clone());
        let dir = root.join(".hack");
        let home = root.join("native");
        let internal = dir.join(".internal");
        let runs = internal.join("native-authored-runs");
        directory(&dir);
        let probe = || EmptyStore::select(&root, &dir, &home);
        let initial = probe().unwrap();
        assert!(absent(&home) && absent(&internal));
        directory(&home);
        assert!(initial.check().is_none());
        let absent_store = probe().unwrap();
        directory(&internal);
        assert!(absent_store.check().is_none());
        let empty = probe().unwrap();
        directory(&runs);
        assert!(empty.check().is_none() && probe().is_none());
        let marker = runs.join(".gitignore");
        fs::write(&marker, "*\n").unwrap();
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
        for name in [
            "a.json",
            "a.start.json",
            "a.lease.json",
            "a.lock",
            "a.recovery",
            "unknown",
        ] {
            let before = probe().unwrap();
            fs::write(runs.join(name), []).unwrap();
            assert!(before.check().is_none() && probe().is_none(), "{name}");
            fs::remove_file(runs.join(name)).unwrap();
        }
        let other = internal.join("native-runs");
        directory(&other);
        for store in [&runs, &other] {
            let diagnostic = store.join("failed-start-case");
            let clear = || {
                Diagnostics::capture(&dir)
                    .filter(Diagnostics::empty)
                    .map(|_| ())
            };
            assert_eq!(clear(), Some(()));
            directory(&diagnostic);
            assert_eq!(clear(), None);
            fs::remove_dir(&diagnostic).unwrap();
            let tail = store.join("launch.owner-stderr");
            fs::write(&tail, []).unwrap();
            assert_eq!(clear(), None);
            assert!(tail.exists());
            fs::remove_file(tail).unwrap();
        }
        let before = probe().unwrap();
        let moved = root.join("other");
        fs::rename(&runs, &moved).unwrap();
        symlink(&moved, &runs).unwrap();
        assert!(before.check().is_none() && probe().is_none());
    }
}
