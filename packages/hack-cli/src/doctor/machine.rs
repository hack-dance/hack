//! Read-only Native diagnostics shared with the machine audit. The
//! machine path never discovers or consults a project.
mod aliases;
mod binaries;
pub(super) mod direct;
mod hygiene;
mod legacy;
pub(super) mod outside;
mod pool;
mod source;
mod trust;
use super::*;
use crate::{
    native::{self, inventory::Runtime},
    project::{REGISTRY_LIMIT, registration, registry},
};
use hack_runtime_core::provider::setup::InstallationState;
use std::{fs, path::Path};

struct Observation {
    level: &'static str,
    detail: String,
    field: &'static str,
    report: Value,
}
impl Observation {
    fn record(self, audit: &mut Audit, id: &str, start: Instant) {
        audit.record(id, start, self.level, self.detail)[self.field] = self.report;
    }
}

fn stale(path: &Path) -> Option<usize> {
    let data = match settings::read_regular(path, REGISTRY_LIMIT) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(0),
        Err(_) => return None,
    };
    let doc = registry::parse(&data)?;
    let rows = doc["projects"].as_array()?;
    let mut count = 0;
    let mut seen = 0;
    for (row, _) in registry::entries(&doc) {
        seen += 1;
        if fs::metadata(row["repoRoot"].as_str()?).is_err_and(|e| {
            matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            )
        }) {
            count += 1;
        }
    }
    (seen == rows.len()).then_some(count)
}

fn projects(audit: &mut Audit, registry_home: &Path) {
    let start = Instant::now();
    let (level, message) = match stale(&registry_home.join("projects.json")) {
        Some(0) => ("ok", "No stale project entries.".to_owned()),
        Some(n) => (
            "warn",
            format!(
                "{n} stale project {}. Preview with `hack projects prune --dry-run`, then run `hack projects prune`.",
                if n == 1 { "entry" } else { "entries" }
            ),
        ),
        None => (
            "warn",
            "Could not verify all project registry entries.".to_owned(),
        ),
    };
    audit.record("project registry", start, level, message);
}

fn source(exe: &Path, selected: Option<Engine>, runtime: &Runtime<'_>) -> Option<&'static str> {
    match config::configured_engine(None)? {
        Some(Engine::Compose) => None,
        Some(Engine::Native) if settings::var("HACK_RUNTIME_BACKEND")? == "native" => {
            Some("environment")
        }
        Some(Engine::Native) => Some("global"),
        None if selected == Some(Engine::Native) => Some("default"),
        None => {
            let packaged = standard::binary(exe, standard::identity()?)?;
            (standard::machine(true)?.ok()?.0 == "native"
                && packaged.canonicalize().ok()? == runtime.binary)
                .then_some("default")
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Scope<'a> {
    Outside(Option<Engine>),
    Authored,
    Legacy(&'a Project),
}
pub(super) fn run(cmd: &Invocation, exe: &Path, scope: Scope<'_>) -> Option<io::Result<ExitCode>> {
    let signals = QuitSignals::listen().ok()?;
    let result = inspect(cmd, exe, scope, &signals);
    result.or_else(|| interrupted_exit(&signals.status).map(Ok))
}

fn inspect(
    cmd: &Invocation,
    exe: &Path,
    scope: Scope<'_>,
    signals: &QuitSignals,
) -> Option<io::Result<ExitCode>> {
    let signal = &signals.status;
    let machine = cmd.flag("machine");
    let cwd = if machine {
        std::env::current_dir().ok()?
    } else {
        Project::input_start(cmd)?.canonicalize().ok()?
    };
    if !cwd.is_dir() {
        return None;
    }
    let runtime = Runtime::select(exe, signal)?;
    // Finish format selection and all compatibility decisions before
    // starting a single machine observation. Never repeat a partial audit.
    let authored;
    let legacy;
    let (source, root) = match scope {
        Scope::Outside(selected) => {
            authored = None;
            legacy = None;
            (source(exe, selected, &runtime)?, None)
        }
        Scope::Authored => {
            legacy = None;
            authored = Some(config::native_check(cmd, exe, signal)?);
            let project = authored.as_ref()?;
            (project.source, Some(project.root.as_path()))
        }
        Scope::Legacy(project) => {
            authored = None;
            legacy = Some(legacy::Check::prepare(project, &cwd, exe, signal)?);
            (legacy.as_ref()?.source, Some(project.root.as_path()))
        }
    };
    let user = settings::absolute(Path::new(&settings::var("HOME")?))?;
    let home = settings::absolute(
        &settings::activated_cli_home()
            .ok()?
            .or_else(settings::home)?,
    )?;
    // Engine selection reads the caller's config. Once Native is selected,
    // report the same registry that projects and its prune preview use.
    let registry_home = registration::home()?;
    let global = settings::absolute(&settings::config_path()?)?;
    let unavailable = native::setup_guidance(exe, InstallationState::Unavailable)?;
    let mut audit = Audit::default();
    install::machine(&mut audit, cmd, exe, signal.clone())?;
    let start = Instant::now();
    let setup = runtime.setup_status(&cwd);
    let state = setup
        .as_ref()
        .map(|s| s.state)
        .unwrap_or(InstallationState::Unavailable);
    audit.record(
        "native runtime setup",
        start,
        if state == InstallationState::Ready {
            "ok"
        } else {
            "warn"
        },
        native::setup_guidance(exe, state).unwrap_or(unavailable),
    );
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    trust::observe(&mut audit, &runtime);
    let pool = pool::observe(&mut audit, &runtime, &cwd);
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    if let Some(project) = &authored {
        audit.record(
            "native config",
            Instant::now(),
            project.status,
            &project.detail,
        );
        project::env_key(&mut audit, &project.root, signal);
        if let Some(code) = interrupted_exit(signal) {
            return Some(Ok(code));
        }
    } else if let Some(project) = &legacy {
        project.observe(&mut audit, signal);
    }
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    if let Some(root) = root {
        source::observe(&mut audit, &runtime, root, &pool);
    }
    if let Some(check) = &legacy {
        check.builder(&mut audit, setup.as_ref().and_then(|s| s.builder.as_ref()));
    }
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    binaries::observe(&mut audit, exe, &user, &home, signal, root);
    projects(&mut audit, &registry_home);
    if machine {
        hygiene::observe(&mut audit, &global, signal);
    } else if cfg!(target_os = "macos") {
        aliases::observe(&mut audit, &runtime);
    }
    Some(match interrupted_exit(signal) {
        Some(code) => Ok(code),
        None => audit.native(source, machine, cmd.flag("json")),
    })
}
