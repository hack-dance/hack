//! Standalone install checks. No project discovery, probing by executing
//! binaries found on PATH, or permission to start an absent service.
mod facts;

use super::Audit;
use crate::{
    cli::{Invocation, VERSION},
    daemon::control::installation::Installation,
    installation::candidate,
    launcher, output,
    process::{QuitSignals, interrupted_exit},
    prompt, settings,
};
use facts::display;
use std::{
    env, io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Arc, atomic::AtomicUsize},
};

const LEFTOVERS: &str = "install-leftovers";
const DAEMON: &str = "install-daemon-version";

struct Finding {
    id: &'static str,
    problem: bool,
    message: String,
}
impl Finding {
    fn new(id: &'static str, problem: bool, message: impl Into<String>) -> Self {
        Self {
            id,
            problem,
            message: message.into(),
        }
    }
}
struct Check<'a> {
    exe: &'a Path,
    user: PathBuf,
    home: PathBuf,
    selected: PathBuf,
    json: bool,
    engine: (&'static str, &'static str),
    interactive: bool,
    apply: bool,
    probes: bool,
    signal: Arc<AtomicUsize>,
}
impl Check<'_> {
    fn daemon(&self, state: &Installation) -> [Finding; 3] {
        let name = display(&self.home, &self.user);
        let mismatch = state.live && state.version.as_deref() != Some(VERSION);
        let version = if state.live {
            let detail = if mismatch {
                "Select the matching install or stop hackd from its owning install before starting the selected CLI’s daemon."
            } else {
                ""
            };
            let version = state.version.as_deref().unwrap_or("version unknown");
            format!("CLI {VERSION}; hackd {version} in {name}. {detail}")
        } else {
            "No running hackd observed.".into()
        };
        let shared = if let Some(path) = state.image.as_deref().filter(|p| *p != self.exe) {
            let image = display(path, &self.user);
            Finding::new(
                "install-shared-home",
                true,
                format!(
                    "hackd runs {image}; CLI runs {}. Both use {name}. Choose {image} in Desktop if it supports this app, or give the selected CLI its own HACK_HOME before starting hackd.",
                    display(self.exe, &self.user)
                ),
            )
        } else {
            let text = if state.live && state.image.is_none() {
                "Daemon executable unavailable."
            } else {
                "No other daemon executable observed."
            };
            Finding::new(
                "install-shared-home",
                false,
                format!("Selected home: {name}. {text}"),
            )
        };
        let leftovers = if state.stale {
            format!(
                "Leftover hackd PID or socket in {name}. Preview clearing these entries, then confirm; active owners are preserved."
            )
        } else {
            "No leftover hackd state observed.".into()
        };
        [
            Finding::new(DAEMON, mismatch, version),
            shared,
            Finding::new(LEFTOVERS, state.stale, leftovers),
        ]
    }

    fn inspect(&self, state: &Installation) -> Vec<Finding> {
        let paths = env::var_os("PATH").unwrap_or_default();
        let processes = if self.probes {
            candidate::inspect(self.exe, &self.signal).map(|(_, text)| text)
        } else {
            None
        };
        let (old, proxy) = facts::proxy(&self.home, &self.user);
        let [daemon, shared, leftovers] = self.daemon(state);
        vec![
            facts::path(&self.user, &self.selected, &paths),
            facts::capability(),
            daemon,
            shared,
            leftovers,
            facts::marker(&self.home, &self.user, old, processes),
            proxy,
        ]
    }

    fn confirm(&self, preview: &Finding) -> io::Result<bool> {
        if self.apply {
            return Ok(true);
        }
        if !self.interactive {
            return Ok(false);
        }
        output::text(&preview.message)?;
        Ok(
            prompt::ask(&self.signal, |ui| ui.confirm("Apply this repair?", false))
                .unwrap_or(false),
        )
    }

    fn clear(&self, state: &Installation) -> io::Result<(Finding, bool)> {
        let cleanup = match state.leftovers() {
            Err(()) => {
                return Ok((
                    Finding::new(
                        LEFTOVERS,
                        true,
                        "A process or socket is still live. No entries cleared.",
                    ),
                    self.apply,
                ));
            }
            Ok(None) => {
                return Ok((
                    Finding::new(LEFTOVERS, false, "No stale entries to clear."),
                    false,
                ));
            }
            Ok(Some(cleanup)) => cleanup,
        };
        let root = display(&self.home.join("daemon"), &self.user);
        let preview = Finding::new(
            LEFTOVERS,
            true,
            format!(
                "Preview: clear stale PID/socket entries under {root}. Add --yes to recheck ownership and apply."
            ),
        );
        if !self.confirm(&preview)? {
            return Ok((preview, false));
        }
        if cleanup.apply(&self.signal) {
            Ok((
                Finding::new(LEFTOVERS, false, "Cleared stale hackd state."),
                false,
            ))
        } else {
            Ok((
                Finding::new(
                    LEFTOVERS,
                    true,
                    "A live or changed owner was observed; cleanup stopped.",
                ),
                true,
            ))
        }
    }

    fn version(&self, state: &Installation) -> io::Result<(Finding, bool)> {
        if state.current {
            return Ok((
                Finding::new(DAEMON, false, "hackd already matches the selected CLI."),
                false,
            ));
        }
        let Some(replacement) = state.upgrade(self.exe) else {
            return Ok((
                Finding::new(
                    DAEMON,
                    true,
                    "Select the matching CLI, or stop hackd from its owning install and start the selected install. Automatic restart needs an older hackd running this executable.",
                ),
                self.apply,
            ));
        };
        let cli = display(self.exe, &self.user);
        let old = state.version.as_deref().unwrap_or_default();
        let preview = Finding::new(
            DAEMON,
            true,
            format!(
                "Preview: restart hackd {old} from {cli} to run {VERSION}. Add --yes to recheck and apply."
            ),
        );
        if !self.confirm(&preview)? {
            return Ok((preview, false));
        }
        let launched = replacement.apply(state, &self.signal).is_ok();
        let confirmed = launched
            && Installation::observe(&self.home, &self.signal)
                .is_some_and(|after| after.current && after.image.as_deref() == Some(self.exe));
        if confirmed {
            Ok((
                Finding::new(
                    DAEMON,
                    false,
                    format!("Verified hackd {VERSION} from {cli}."),
                ),
                false,
            ))
        } else {
            let code = if launched { 0 } else { 1 };
            Ok((
                Finding::new(
                    DAEMON,
                    true,
                    format!(
                        "Daemon restart exited {code}; the selected version and executable could not be confirmed. Check hack daemon status --json."
                    ),
                ),
                true,
            ))
        }
    }

    fn report(&self, rows: &[Finding], refused: bool) -> io::Result<ExitCode> {
        if let Some(code) = interrupted_exit(&self.signal) {
            return Ok(code);
        }
        if self.json {
            let mut audit = Audit::default();
            for row in rows {
                audit.installation(row.id, row.problem, &row.message)
            }
            audit.json(self.engine.0, self.engine.1, None)?;
        } else {
            for row in rows {
                output::text(&format!("{}: {}", row.id, row.message))?
            }
        }
        Ok(if refused {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        })
    }

    fn run(&self, id: Option<&str>, state: Installation) -> io::Result<ExitCode> {
        let (row, refused) = match id {
            None => return self.report(&self.inspect(&state), false),
            Some(LEFTOVERS) => self.clear(&state)?,
            Some(DAEMON) => self.version(&state)?,
            Some(id) => {
                let Some(row) = self.inspect(&state).into_iter().find(|r| r.id == id) else {
                    return output::failure(self.json, "E_USAGE", "Unknown install check.");
                };
                let refused = self.apply && row.problem;
                (row, refused)
            }
        };
        self.report(&[row], refused)
    }
}

pub(super) fn selected(cmd: &Invocation) -> bool {
    cmd.flag("install-checks")
        || matches!(
            cmd.value("only"),
            Some(
                LEFTOVERS
                    | DAEMON
                    | "install-path"
                    | "install-capabilities"
                    | "install-global-stack"
                    | "install-home-version"
                    | "install-shared-home"
            )
        )
}
fn selection<'a>(cmd: &Invocation, exe: &'a Path, signal: Arc<AtomicUsize>) -> Option<Check<'a>> {
    let json = cmd.flag("json");
    let user = settings::absolute(Path::new(&settings::var("HOME")?))?;
    let selected = if settings::var("HACK_CANDIDATE_ENTRYPOINT")?
        .trim()
        .is_empty()
    {
        exe.to_owned()
    } else {
        PathBuf::from(launcher::launcher_name(exe)?)
    };
    let home = settings::absolute(
        &settings::activated_cli_home()
            .ok()?
            .or_else(settings::home)?,
    )?;
    Some(Check {
        exe,
        user,
        home,
        selected,
        json,
        engine: super::standalone_engine()?,
        interactive: !cmd.flag("machine") && !json && prompt::available(cmd)?,
        apply: cmd.flag("yes"),
        probes: settings::var("HACK_HOST_PROBES_DISABLE")? != "1",
        signal,
    })
}

pub(super) fn machine(
    audit: &mut Audit,
    cmd: &Invocation,
    exe: &Path,
    signal: Arc<AtomicUsize>,
) -> Option<()> {
    let check = selection(cmd, exe, signal)?;
    let state = Installation::observe(&check.home, &check.signal)?;
    for row in check.inspect(&state) {
        audit.installation(row.id, row.problem, &row.message);
    }
    Some(())
}

pub(super) fn execute(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    let json = cmd.flag("json");
    let allowed = if cmd.flag("install-checks") {
        cmd.only(&["install-checks", "json", "no-interactive"])
    } else {
        cmd.flag("fix") && cmd.only(&["fix", "only", "yes", "json", "no-interactive"])
    };
    if !allowed {
        return Some(output::usage(
            json,
            "doctor",
            "Use --install-checks [--json], or --fix --only <install repair> [--yes] [--json].",
        ));
    }
    let quit = QuitSignals::listen().ok()?;
    let check = selection(cmd, exe, quit.status.clone())?;
    let state = Installation::observe(&check.home, &check.signal)?;
    Some(check.run(cmd.value("only"), state))
}
