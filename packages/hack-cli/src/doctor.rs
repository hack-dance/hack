//! Local Compose diagnostics. Do not fall back after probing or repairing.
mod generated;
mod ignore;
mod install;
mod integrity;
mod machine;
mod preflight;
mod project;
pub(crate) use generated::generated_files;
mod report;
use crate::{
    cli::Invocation,
    compose::{AtRest, Compose, Hygiene},
    config::{self, Engine},
    host::Program,
    output,
    process::{QuitSignals, interrupted_exit},
    project::Project,
    prompt, settings, standard,
};
use report::Audit;
use serde_json::{Value, json};
use std::{io, process::ExitCode, sync::atomic::AtomicUsize, time::Instant};

struct Target {
    project: Project,
    compose: Compose,
    source: &'static str,
}

impl Target {
    fn select(cmd: &Invocation) -> Option<Self> {
        let project = Project::select(cmd).ok()?;
        let compose = Compose::read(&project, &project.root)?;
        if standard::selected(&project.root)? == Some(config::Engine::Native)
            || settings::pending_candidate()
        {
            return None;
        }
        let source = engine(&compose)?;
        Some(Self {
            project,
            compose,
            source,
        })
    }
    fn current(&self) -> Option<()> {
        (self.project.unchanged()
            && Compose::read(&self.project, &self.project.root)? == self.compose
            && engine(&self.compose)? == self.source)
            .then_some(())
    }
}
fn engine(compose: &Compose) -> Option<&'static str> {
    match config::configured_engine(Some(&compose.settings))? {
        Some(Engine::Native) => None,
        Some(Engine::Compose) if settings::var("HACK_RUNTIME_BACKEND")? == "compose" => {
            Some("environment")
        }
        Some(Engine::Compose) if compose.settings.pointer("/runtime/engine").is_some() => {
            Some("project")
        }
        Some(Engine::Compose) => Some("global"),
        None => Some("default"),
    }
}

fn tools(audit: &mut Audit, signal: &AtomicUsize) {
    for (id, name) in [
        ("bun", "bun"),
        ("docker", "docker"),
        ("brew (optional)", "brew"),
        ("dnsmasq (optional)", "dnsmasq"),
        ("mkcert (optional)", "mkcert"),
        ("fzf (optional)", "fzf"),
        ("tmux (sessions)", "tmux"),
        ("mutagen", "mutagen"),
        ("go (optional)", "go"),
        ("caddy (optional)", "caddy"),
        ("asdf (optional)", "asdf"),
    ] {
        let started = Instant::now();
        if let Some(path) = Program::on_path(name) {
            audit.record(
                id,
                started,
                "ok",
                path.to_string_lossy().replace(char::is_control, "?"),
            );
        } else if name == "docker" {
            audit.record(id, started, "error", "Not found in PATH");
        } else {
            audit.record(id, started, "warn", "Not found (optional)");
        }
    }
    for (name, args) in [
        ("docker compose", &["compose", "version", "--short"][..]),
        ("docker daemon", &["info", "--format", "{{.ID}}"][..]),
    ] {
        let started = Instant::now();
        let available = crate::compose::doctor_probe(args, signal);
        if available {
            audit.record(name, started, "ok", "Available");
        } else {
            audit.record(
                name,
                started,
                "error",
                "Unavailable. Check Docker and the selected context.",
            );
        }
    }
}

fn ask(interactive: bool, signal: &AtomicUsize, message: &str) -> io::Result<bool> {
    if !interactive {
        return Ok(true);
    }
    match prompt::ask(signal, |p| p.confirm(message, true)) {
        Ok(choice) => Ok(choice),
        Err(prompt::Error::Canceled) => Ok(false),
        Err(_) => Err(io::Error::other(
            "Unable to read the terminal confirmation.",
        )),
    }
}

impl Target {
    fn run(&self, cmd: &Invocation, interactive: bool) -> io::Result<ExitCode> {
        let signals = QuitSignals::listen()?;
        let signal = &signals.status;
        let project = &self.project;
        let compose = &self.compose;
        let mut audit = Audit::default();
        tools(&mut audit, signal);
        if let Some(exit) = interrupted_exit(signal) {
            return Ok(exit);
        }
        audit.record(
            "project",
            Instant::now(),
            "ok",
            "Found local Compose configuration",
        );
        project::inspect(self, signal, &mut audit);
        audit.observe("DEV_HOST", || {
            let present = ["dev_host", "devHost"].iter().any(|key| {
                compose.settings[*key]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
            });
            if present {
                (true, "Project host configured".into())
            } else {
                (false, "Missing project host".into())
            }
        });
        audit.observe("sessions mux", || {
            let available = settings::config_path()
                .and_then(|path| crate::session::config::select(&project.root, &path))
                .is_some();
            if available {
                (true, "Session backend selected".into())
            } else {
                (false, "Unable to resolve the session backend".into())
            }
        });
        let started = Instant::now();
        let ignore = ignore::Ignore::inspect(project, signal);
        let (ok, message) = ignore.describe();
        audit.record(
            "hack gitignore",
            started,
            if ok { "ok" } else { "warn" },
            message,
        );
        let started = Instant::now();
        let hygiene = Hygiene::inspect(project, compose, signal);
        let (ok, msg) = hygiene.as_ref().map(Hygiene::report).unwrap_or_else(|| {
            (
                false,
                "Unable to verify lifecycle state. No session was modified.".into(),
            )
        });
        audit.record(
            "lifecycle hygiene",
            started,
            if ok { "ok" } else { "warn" },
            msg,
        );

        let started = Instant::now();
        let mut generated = AtRest::inspect(&project.dir);
        let (ok, msg) = generated.as_ref().map(AtRest::report).unwrap_or_else(|| {
            (
                false,
                "Could not verify the generated Compose env override. Values omitted.".into(),
            )
        });
        audit.record(
            "compose env at rest",
            started,
            if ok { "ok" } else { "warn" },
            msg,
        );

        if let Some(exit) = interrupted_exit(signal) {
            return Ok(exit);
        }
        let mut exit = audit.emit(self.source, cmd.flag("json"), None)?;
        if cmd.flag("fix") && ask(interactive, signal, "Start guided remediation steps now?")? {
            if ignore.needed()
                && ask(
                    interactive,
                    signal,
                    "Update the managed ignore block in .hack/.gitignore?",
                )?
            {
                if ignore.apply(self, cmd, signal).1 {
                    output::text("Verified .hack/.gitignore. Existing user lines preserved.")?;
                } else {
                    output::diagnostic("Could not verify the updated .hack/.gitignore.");
                    exit = ExitCode::FAILURE;
                }
            }
            if let Some(file) = &mut generated
                && file.repairable()
                && ask(
                    interactive,
                    signal,
                    "Remove the generated Compose override containing literal values?",
                )?
            {
                if file.repair(|| self.current()).is_ok() {
                    output::text(
                        "Removed .hack/.internal/compose.env.override.yml (values omitted).",
                    )?;
                } else {
                    output::diagnostic(
                        "Could not confirm removal of the generated override (values omitted).",
                    );
                    exit = ExitCode::FAILURE;
                }
            }
            if self.current().is_some()
                && let Some((done, total)) =
                    hygiene.and_then(|state| state.repair(project, compose, signal))
            {
                output::text(&format!(
                    "lifecycle repair: removed {done} of {total} owned orphan sessions."
                ))?;
                if done != total {
                    exit = ExitCode::FAILURE;
                }
            }
        }
        Ok(interrupted_exit(signal).unwrap_or(exit))
    }
}

fn standalone_engine() -> Option<(&'static str, &'static str)> {
    Some(match settings::var("HACK_RUNTIME_BACKEND")?.trim() {
        "native" => ("native", "environment"),
        "compose" => ("compose", "environment"),
        _ => ("compose", "default"),
    })
}

fn disk(cmd: &Invocation, exe: &std::path::Path) -> Option<io::Result<ExitCode>> {
    let json = cmd.flag("json");
    if !cmd.only(&["disk", "json", "no-interactive"]) {
        return Some(output::failure(
            json,
            "E_USAGE",
            "--disk is a standalone read-only audit. Combine it with --json for machine output.",
        ));
    }
    let start = Instant::now();
    if let Some(message) = crate::native::platform_refusal() {
        return Some(output::failure(json, "E_UNSUPPORTED_PLATFORM", &message));
    }
    // As for native disk-usage, an external runtime owns its own format.
    crate::native::bundled(exe)?;
    let home = crate::native::selected_home()?;
    // The standalone audit skips project and global engine selection.
    let (engine, source) = standalone_engine()?;
    crate::disk::inspect(&home, json, |report| {
        let detail = report.detail();
        if json {
            let mut audit = Audit::default();
            audit.record(
                "native disk usage",
                start,
                if report.complete { "ok" } else { "warn" },
                detail,
            );
            audit.json(engine, source, None)?;
        } else {
            output::text(&format!("Native home disk usage · {detail}"))?;
        }
        Ok(ExitCode::SUCCESS)
    })
}

pub(crate) fn execute(cmd: &Invocation, exe: &std::path::Path) -> Option<io::Result<ExitCode>> {
    // The candidate chooses its home before command-specific validation.
    // The standard Native audit must leave Compose inventory untouched.
    let selected = if settings::pending_candidate()
        && (cmd.flag("machine") || cmd.flag("native-preflight") || cmd.value("profile").is_some())
    {
        let engine = if cmd.flag("disk") {
            Engine::Native
        } else if cmd.flag("machine") {
            config::selected_engine(None)?
        } else {
            match standard::candidate::project_engine(cmd)? {
                Ok(engine) => engine,
                Err(refusal) => return Some(refusal.show(cmd.flag("json"))),
            }
        };
        if engine == Engine::Native
            && let Err(message) = settings::activated_cli_home()
        {
            return Some(output::failure(
                cmd.flag("json"),
                "E_CONFIG_INVALID",
                message,
            ));
        }
        Some(engine)
    } else {
        None
    };
    if install::selected(cmd) {
        return install::execute(cmd, exe);
    }
    if cmd.flag("disk") {
        return disk(cmd, exe);
    }
    if cmd.flag("machine") && !cmd.only(&["machine", "json", "no-interactive"]) {
        return Some(output::usage(
            cmd.flag("json"),
            "doctor",
            "--machine accepts only --json; project selection and repair flags are not allowed.",
        ));
    }
    if cmd.flag("machine") {
        return machine::run(cmd, exe, machine::Scope::Outside(selected));
    }
    if cmd.value("only").is_some() || cmd.flag("yes") {
        return ignore::selected(cmd);
    }
    if cmd.flag("native-preflight") {
        return preflight::run(cmd, exe, selected);
    }
    if cmd.value("profile").is_some() {
        return Some(output::usage(
            cmd.flag("json"),
            "doctor",
            "--profile applies only to --native-preflight.",
        ));
    }
    if !cmd.only(&["path", "json", "no-interactive", "fix"]) {
        return None;
    }
    if cmd.flag("json") && cmd.flag("fix") {
        return Some(output::failure(
            true,
            "E_USAGE",
            "--json cannot be combined with --fix or --migrate-env-config because repair commands mutate state. Run the repair and JSON audit separately.",
        ));
    }
    if !cmd.flag("fix") {
        let start = Project::input_start(cmd)?.canonicalize().ok()?;
        let family = config::legacy::discover(&start)?;
        if matches!(family, config::legacy::Family::Native) {
            return machine::run(cmd, exe, machine::Scope::Authored);
        }
        if matches!(family, config::legacy::Family::Absent) {
            if let Some(result) = machine::outside::run(cmd, exe) {
                return Some(result);
            }
            let engine = if settings::pending_candidate() {
                Some(config::selected_engine(None)?)
            } else {
                None
            };
            return machine::run(cmd, exe, machine::Scope::Outside(engine));
        }
        if let config::legacy::Family::Compose(ref project) = family {
            let engine = if settings::pending_candidate() {
                match standard::candidate::project_engine(cmd)? {
                    Ok(engine) => engine,
                    Err(refusal) => return Some(refusal.show(cmd.flag("json"))),
                }
            } else {
                let doc = Compose::settings(project, &start)?;
                config::selected_engine(Some((&doc, &project.root)))?
            };
            if engine == Engine::Native {
                if let Some(result) = machine::direct::run(cmd, exe, project, &start) {
                    return Some(result);
                }
                return machine::run(cmd, exe, machine::Scope::Legacy(project));
            }
        }
    }
    let target = Target::select(cmd)?;
    let interactive = cmd.flag("fix") && prompt::available(cmd)?;
    Some(target.run(cmd, interactive))
}
