//! Observation keeps the registry read-only. Direct listings may also
//! refresh the current checkout and discover live Compose projects.
pub(crate) mod autostart;
mod live;
pub use autostart::{change as change_autostart, list as list_autostart, run as run_autostart};
mod cache;
mod candidate;
mod checkout;
pub(crate) mod copies;
mod direct;
mod meta;
mod native_status;
pub(crate) use native_status::NativeSummary;
mod sessions;
pub(crate) mod snapshot;
mod status;
mod temporary;
mod view;

use crate::{
    cli::Invocation,
    config::{Engine, selected_engine},
    output,
    process::QuitSignals,
    project::{self, registry},
    settings,
};
use serde_json::Value;
use std::{io, path::Path, process::ExitCode, sync::atomic::Ordering};
use view::Project;

struct Engines {
    environment: Option<&'static str>,
    global: Option<&'static str>,
    scoped: Option<(&'static str, &'static str)>,
}

impl Engines {
    fn read(path: &Path, forced: Option<&'static str>) -> Option<Self> {
        let raw = settings::var("HACK_RUNTIME_BACKEND")?;
        let environment = forced.or(match raw.as_str() {
            "native" => Some("native"),
            "compose" => Some("compose"),
            _ => None,
        });
        let config = match settings::read_regular(path, hack_config_compiler::MAX_INPUT_BYTES) {
            Ok(bytes) => serde_json::from_slice::<Value>(&bytes).ok()?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Value::Null,
            _ => return None,
        };
        if config
            .get("controlPlane")
            .and_then(|v| v.get("extensions"))
            .is_some()
        {
            return None;
        }
        Some(Self {
            environment,
            global: checkout::engine(&config)?,
            scoped: None,
        })
    }

    fn project_choice(
        &self,
        projects: &[Project<'_>],
    ) -> Option<Option<(&'static str, &'static str)>> {
        let [project] = projects else {
            return crate::standard::listing_choice(None);
        };
        let root = project.row["repoRoot"].as_str().map(Path::new);
        let choice = crate::standard::listing_choice(root)?;
        if choice.is_some()
            && (self.environment.is_some()
                || project.checkout.engine.is_some()
                || self.global.is_some())
        {
            return None;
        }
        Some(choice)
    }

    fn select(&self, project: Option<&'static str>) -> (&'static str, &'static str) {
        if let Some(engine) = self.environment {
            (engine, "environment")
        } else if let Some(engine) = project {
            (engine, "project")
        } else if let Some(engine) = self.global {
            (engine, "global")
        } else {
            (self.scoped.map_or("compose", |c| c.0), "default")
        }
    }
}

fn rows<'a>(
    registry: &'a Value,
    filter: Option<&str>,
    engines: &Engines,
) -> Option<Vec<Project<'a>>> {
    listing_rows(registry, filter, engines, Listing::Metadata, None)
}

/// This cheap hint can invalidate a daemon response. It cannot choose
/// a backend until the saved base mapping has been validated.
fn direct_candidate(row: &Value) -> bool {
    let (Some(root), Some(dir)) = (row["repoRoot"].as_str(), row["projectDir"].as_str()) else {
        return false;
    };
    let path = Path::new(dir);
    path.is_absolute()
        && path == Path::new(root).join(".hack")
        && (!crate::inputs::absent(&path.join(".internal/native-runs"))
            || cfg!(direct_authored)
                && !crate::inputs::absent(&path.join(".internal/native-authored-runs")))
}

fn saved_candidate(data: &Value, filter: Option<&str>) -> bool {
    registry::entries(data).any(|(row, name)| {
        // A linked checkout can have its own saved branch records even
        // when the primary has never been started. A primary-only daemon
        // snapshot cannot attest to this observation.
        filter.is_none_or(|f| project::slug(&name).as_deref() == Some(f))
            && (direct_candidate(row)
                || row["repoRoot"].as_str().is_some_and(|root| {
                    Path::new(root).is_absolute()
                        && !crate::inputs::absent(&Path::new(root).join(".git/worktrees"))
                })
                || row["worktrees"]
                    .as_array()
                    .is_some_and(|trees| !trees.is_empty()))
    })
}

// Reporting missing evidence is distinct from accepting another engine.
// An explicit runtime must still be interpreted by its own observer.
fn missing_native(exe: &Path) -> Option<bool> {
    Some(
        settings::trim(&settings::var("HACK_NATIVE_BINARY")?).is_empty()
            && !crate::native::installed(exe)?
            && !crate::native::direct::host::without_pool(exe),
    )
}

fn observe_native(
    projects: &mut [Project<'_>],
    engines: &Engines,
    branch: Option<(&str, &str)>,
    exe: &Path,
    signal: &std::sync::atomic::AtomicUsize,
) -> Option<()> {
    for p in projects {
        if engines.select(p.checkout.engine).0 != "native" {
            continue;
        }
        if signal.load(Ordering::Relaxed) != 0 {
            return Some(());
        }
        p.live.observation = Some(if !p.checkout.present || missing_native(exe)? {
            crate::native::direct::listing::Observation::Unavailable
        } else {
            if p.checkout.native && !cfg!(direct_authored) {
                return None;
            }
            live::observe_native(p, branch, exe, signal)?
        });
    }
    Some(())
}

#[derive(Clone, Copy, PartialEq)]
enum Listing {
    Metadata,
    Runtime,
    Offline,
    ObserveRuntime,
}

impl Listing {
    fn lists_authored_worktrees(self) -> bool {
        self == Self::Offline || (self != Self::Metadata && cfg!(direct_authored))
    }
}

fn listing_rows<'a>(
    registry: &'a Value,
    filter: Option<&str>,
    engines: &Engines,
    listing: Listing,
    signal: Option<&std::sync::atomic::AtomicUsize>,
) -> Option<Vec<Project<'a>>> {
    let mut projects = Vec::new();
    let mut remaining = 16 * 1024 * 1024;
    for (row, name) in registry::entries(registry) {
        if filter.is_some() && project::slug(&name).as_deref() != filter {
            continue;
        }
        if filter.is_some()
            && (!projects.is_empty()
                || registry::entries(registry)
                    .filter(|(r, _)| r["id"] == row["id"])
                    .count()
                    != 1)
        {
            // Preserve the registry owner's ambiguity diagnostic.
            return None;
        }
        if !name.is_ascii() || projects.len() >= 1024 {
            return None;
        }
        let checkout = checkout::inspect(row, engines, &mut remaining, listing, signal)?;
        let mut project = Project {
            live: Default::default(),
            row,
            name,
            checkout,
        };
        if listing != Listing::Metadata {
            live::recorded::read(&mut project, &mut remaining)?;
        }
        projects.push(project);
    }
    projects.sort_by(|a, b| output::locale_cmp(&a.name, &b.name));
    Some(projects)
}

/// Native status observes the selected project only. In particular a
/// per-project selection must not fall through to a global Docker scan.
pub fn observe_status(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if let Ok(project) = project::Project::select(cmd) {
        let start = project.origin(cmd);
        let authored = crate::inputs::Authored::select(&project, start);
        let config = if let Some(file) = &authored {
            Some(hack_config_compiler::read_document(file.text.as_bytes()).ok()?)
        } else {
            crate::compose::Compose::settings(&project, start)
        };
        if let Some(config) = config
            && selected_engine(Some((&config, &project.root)))? == Engine::Native
        {
            if let Some(reason) = crate::native::platform_refusal() {
                let engines = Engines::read(&settings::config_path()?, None)?;
                let (_, source) = engines.select(checkout::engine(&config)?);
                return Some(native_status::unsupported(
                    cmd.flag("json"),
                    source,
                    &reason,
                ));
            }
            if authored.is_some() {
                return crate::authored::dispatch(cmd, exe);
            }
            // A Direct VM would already have answered in native::direct.
            return None;
        }
    }
    observe(cmd, exe)
}

pub fn observe(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    let mut query = crate::daemon::ProjectQuery::default();
    let signals = QuitSignals::listen().ok()?;
    let result = observe_inner(cmd, exe, &mut query, &signals)
        .or_else(|| crate::process::interrupted_exit(&signals.status).map(Ok));
    if result.is_none() && query.attempted() {
        return Some(output::failure(
            true,
            "E_CONFIG_INVALID",
            "Could not verify the local listing after contacting the daemon. Check project settings and retry.",
        ));
    }
    result
}

fn observe_inner(
    cmd: &Invocation,
    exe: &Path,
    query: &mut crate::daemon::ProjectQuery,
    signals: &QuitSignals,
) -> Option<io::Result<ExitCode>> {
    let json = cmd.flag("json");
    if cmd.flag("observe") && (!json || cmd.flag("meta")) {
        return Some(output::usage(
            json,
            "projects",
            "--observe requires --json and cannot use --meta.",
        ));
    }
    if cmd.flag("runtime") && !cmd.flag("observe") {
        return Some(output::usage(
            json,
            "projects",
            "--runtime requires --observe.",
        ));
    }
    if (cmd.flag("summary") || cmd.flag("timings")) && !json {
        return Some(output::usage(
            false,
            "projects",
            "--summary and --timings require --json.",
        ));
    }
    let status = cmd.path == "status";
    let observe = cmd.flag("observe");
    if !cmd.only(&[
        "json",
        "observe",
        "runtime",
        "timings",
        "branch",
        "no-daemon",
        "details",
        "meta",
        "summary",
        "project",
        "all",
        "include-global",
        "no-interactive",
    ]) {
        return None;
    }
    let timings = output::Timings::new(cmd.flag("timings"));
    let summary = cmd.flag("summary");
    let raw_branch = cmd
        .value("branch")
        .map(settings::trim)
        .filter(|s| !s.is_empty());
    let branch = raw_branch.map(|s| project::slug(s).unwrap_or_else(|| "branch".into()));
    if summary && (cmd.flag("meta") || cmd.flag("details") || branch.is_some()) {
        return Some(output::usage(
            true,
            "projects",
            "--summary cannot be combined with --meta, --details, or --branch.",
        ));
    }
    let request = cmd.value("project").map(settings::trim);
    let filter = match request.map(project::selector).transpose() {
        Ok(value) => value,
        Err(message) => {
            return Some(output::usage(
                json,
                if status { "status" } else { "projects" },
                message,
            ));
        }
    };
    // A named live listing must resolve the exact checkout before
    // choosing a home. Offline filters never probe the project engine.
    let pending = settings::pending_candidate();
    let named = if pending && !status && filter.is_some() && (!observe || cmd.flag("runtime")) {
        match candidate::Named::select(cmd)? {
            Ok(choice) => choice,
            Err(error) => return Some(error.show(json)),
        }
    } else {
        None
    };
    let forced = if pending {
        let choice = match &named {
            Some(binding) => binding.engine,
            None => selected_engine(None)?,
        };
        Some(match choice {
            Engine::Native => "native",
            Engine::Compose => "compose",
        })
    } else {
        None
    };
    let home = if forced == Some("native") {
        match settings::activated_cli_home() {
            Ok(h) => h,
            Err(message) => return Some(output::failure(json, "E_CONFIG_INVALID", message)),
        }
    } else {
        None
    };
    let global_path = match &home {
        Some(dir) => dir.join("hack.config.json"),
        None => settings::config_path()?,
    };
    if !global_path.is_absolute()
        || !settings::var("COMPOSE_PROJECT_NAME")?.is_empty()
        || !settings::var("COMPOSE_ENV_FILES")?.is_empty()
    {
        return None;
    }
    let mut engines = Engines::read(&global_path, forced)?;
    let outside =
        status && !settings::pending_candidate() && crate::standard::outside_project(cmd)?;
    let mut machine_reason = None;
    if status {
        let (mut engine, source) = engines.select(None);
        if outside
            && source == "default"
            && let Some(identity) = crate::standard::identity()
        {
            let binary = crate::standard::binary(exe, identity);
            let (selected, reason) = match crate::standard::machine(binary.is_some())? {
                Ok(choice) => choice,
                Err(error) => return Some(error.show(json)),
            };
            engine = selected;
            machine_reason = Some(reason);
        }
        if engine == "native" {
            return if outside {
                native_status::without_project(exe, json, source)
            } else {
                None
            };
        }
    }
    let machine = if !status
        && filter.is_none()
        && branch.is_none()
        && (!observe || cmd.flag("runtime"))
        && engines.environment.is_none()
        && engines.global.is_none()
    {
        crate::native::direct::listing::Machine::selected(exe)?
    } else {
        None
    };
    let mixed_status = outside && branch.is_none() && engines.environment.is_none();
    let scan_runtime = !observe || cmd.flag("runtime");
    let listing = if status && !mixed_status {
        Listing::Metadata
    } else if !scan_runtime {
        Listing::Offline
    } else if observe {
        Listing::ObserveRuntime
    } else {
        Listing::Runtime
    };
    let path = global_path.with_file_name("projects.json");
    let original = timings.measure("registry_ms", || registry::read(&path))?;
    if let Some(binding) = &named
        && !binding.registered(&original, filter.as_deref()?)
    {
        return None;
    }
    let root = path.parent()?;
    let mut edit = if observe {
        None
    } else {
        if !json {
            direct::local(cmd, root, branch.is_some())?;
        }
        let mut plan = direct::Plan::new(&original, &path)?;
        timings.measure("cwd_registration_ms", || plan.cwd(&signals.status))?;
        Some(plan)
    };
    if let Some(edit) = &edit
        && json
        && branch.is_none()
        // Named listings validate their selected checkout and engine
        // against the reply. Saved Direct state needs a live observation.
        && !saved_candidate(&edit.data, filter.as_deref())
        && !cmd.flag("no-daemon")
    {
        let request = cache::Request {
            cmd,
            machine_reason,
            filter: filter.as_deref(),
            registry: &edit.data,
            root,
            timings: &timings,
            engines: &engines,
            signal: &signals.status,
        };
        let hit = request.read(query, listing)?;
        if let Some(exit) = crate::process::interrupted_exit(&signals.status) {
            return Some(Ok(exit));
        }
        if named.as_ref().is_some_and(|binding| !binding.current(cmd))
            || (query.attempted()
                && engines.environment.is_none()
                && Engines::read(&global_path, None)?.global != engines.global)
        {
            return Some(output::failure(
                json,
                "E_CONFIG_INVALID",
                "The selected project changed during observation. Run the command again.",
            ));
        }
        if let Some(hit) = hit {
            if let Err(e) = edit.finish(root, &signals.status) {
                return Some(output::failure(json, "E_CONFIG_INVALID", &e.to_string()));
            }
            return Some(timings.send_cached(hit.data, hit.profile, &signals.status));
        }
    }
    let scan = if scan_runtime {
        Some(live::scan(&signals.status, cmd, &timings)?)
    } else {
        None
    };
    if let (Some(edit), Some(scan)) = (&mut edit, &scan) {
        timings.measure("auto_register_ms", || {
            edit.runtime(scan, root, &signals.status)
        })?;
    }
    let data = edit.as_ref().map_or(&original, |plan| &plan.data);
    let global = autostart::Global::read(data)?;
    let cwd_filter = if branch.is_some() && filter.is_none() {
        live::branch_filter(data)?
    } else {
        None
    };
    let effective = filter.as_deref().or(cwd_filter.as_deref());
    let mut projects = timings.measure("project_views_ms", || {
        listing_rows(data, effective, &engines, listing, Some(&signals.status))
    })?;
    // Unregistered aliases may have been pasted into the wrong option.
    // Never echo their normalized spelling in output or subprocesses.
    let filter_redacted = projects.is_empty() && filter.as_deref() != request;
    let engine = if status {
        let (engine, engine_source) = engines.select(None);
        Some(status::Engine {
            engine,
            engine_source,
            engine_reason: machine_reason,
            provider: scan.as_ref()?.provider,
        })
    } else {
        None
    };
    if mixed_status {
        for p in &mut projects {
            if engines.select(p.checkout.engine).0 != "native" {
                continue;
            }
            use crate::native::direct::listing;
            // Docker inventory cannot establish a Native project's state.
            // Without a runtime, even configured routes are unobservable.
            let (observation, routes) = if p.checkout.present && missing_native(exe)? {
                (listing::Observation::Unavailable, Vec::new())
            } else {
                if (p.checkout.native && !cfg!(direct_authored)) || !direct_candidate(p.row) {
                    return None;
                }
                let project = project::Project::exact(
                    Path::new(p.row["repoRoot"].as_str()?),
                    Path::new(p.row["projectDir"].as_str()?),
                )?;
                listing::status(&project, exe, &signals.status)?
            };
            p.live.observation = Some(observation);
            p.live.status = Some(status::Status {
                routes,
                env_freshness: None,
            });
            if let Some(exit) = crate::process::interrupted_exit(&signals.status) {
                return Some(Ok(exit));
            }
        }
    } else if !status && scan.is_some() {
        let Some(choice) = engines.project_choice(&projects) else {
            return Some(output::failure(
                json,
                "E_CONFIG_INVALID",
                "The selected project changed during observation. Run the command again.",
            ));
        };
        engines.scoped = choice;
        observe_native(
            &mut projects,
            &engines,
            branch.as_deref().zip(raw_branch),
            exe,
            &signals.status,
        )?;
        let signal = signals.status.load(Ordering::Relaxed);
        if signal != 0 {
            return Some(Ok(ExitCode::from(128 + signal as u8)));
        }
    }
    #[cfg(direct_authored)]
    if let Some(machine) = &machine {
        for p in projects
            .iter_mut()
            .filter(|p| p.checkout.present && p.checkout.native && p.checkout.engine.is_none())
        {
            if let Some(exit) = crate::process::interrupted_exit(&signals.status) {
                return Some(Ok(exit));
            }
            let dir = Path::new(p.row["projectDir"].as_str()?);
            if crate::inputs::absent(&dir.join(".internal/native-authored-runs")) {
                continue;
            }
            let project = project::Project::exact(Path::new(p.row["repoRoot"].as_str()?), dir)?;
            if let Some(observation) = machine.observe(&project, exe, &signals.status) {
                p.live.observation = Some(observation);
                p.live.implicit_direct = true;
            }
        }
    }
    let report = if let Some(scan) = scan {
        live::project(scan, &mut projects, &engines, data, cmd, effective)?
    } else {
        view::Report::default()
    };
    if let Some(machine) = machine {
        for p in &mut projects {
            if let Some(code) = crate::process::interrupted_exit(&signals.status) {
                return Some(Ok(code));
            }
            if !p.checkout.present
                || p.checkout.native
                || p.checkout.engine.is_some()
                || p.live.runtime().is_some()
                || !direct_candidate(p.row)
            {
                continue;
            }
            let project = project::Project::exact(
                Path::new(p.row["repoRoot"].as_str()?),
                Path::new(p.row["projectDir"].as_str()?),
            )?;
            if let Some(observation) = machine.observe(&project, exe, &signals.status) {
                p.live.observation = Some(observation);
                p.live.implicit_direct = true;
            }
        }
    }
    if let Some(branch) = branch.as_deref() {
        live::project_branch(
            &mut projects,
            branch,
            raw_branch?,
            effective.is_some(),
            &engines,
            !observe || cmd.flag("runtime"),
        )?;
    }
    let details = status || cmd.flag("meta") || cmd.flag("details") || branch.is_some();
    let color = !json && settings::color()?;
    if status || !json && details {
        status::inspect(&mut projects, branch.as_deref(), cmd, &signals.status)?;
    }
    let all = timings.measure("project_views_ms", || {
        sessions::read(&signals.status, home.as_deref(), forced)
    });
    let signal = signals.status.load(Ordering::Relaxed);
    if signal != 0 {
        return Some(Ok(ExitCode::from(128 + signal as u8)));
    }
    let all = match all {
        Ok(s) => s,
        Err(e) => return Some(Err(e)),
    };
    if cmd.flag("meta") {
        timings.measure("metadata_ms", || {
            for item in &mut projects {
                item.live.meta = Some(if item.row.is_null() || item.checkout.native {
                    None
                } else {
                    Some(meta::Meta::read(item, &all, &signals.status)?)
                });
            }
            Some(())
        })?;
    }
    if registry::read(&path).as_ref() != Some(&original)
        || named.as_ref().is_some_and(|binding| !binding.current(cmd))
        || engines.scoped.is_some() && engines.project_choice(&projects) != Some(engines.scoped)
    {
        return Some(output::failure(
            json,
            "E_CONFIG_INVALID",
            "The project registry changed during observation. Run the command again.",
        ));
    }
    if let Some(edit) = edit.as_ref()
        && let Err(e) = edit.finish(root, &signals.status)
    {
        return Some(output::failure(json, "E_CONFIG_INVALID", &e.to_string()));
    }
    let projects = view::Rows {
        timings: &timings,
        projects: &projects,
        summary,
        global: &global,
        engines: &engines,
        sessions: &all,
    };
    let response = view::Observation {
        engine,
        branch: branch.as_deref(),
        autostart_global: &global,
        observe,
        runtime_requested: observe.then_some(cmd.flag("runtime")),
        detail_level: summary.then_some("summary"),
        generated_at: output::now(),
        filter: filter.as_deref().filter(|_| !filter_redacted),
        filter_redacted,
        include_global: cmd.flag("include-global"),
        include_unregistered: cmd.flag("all"),
        include_meta: cmd.flag("meta"),
        runtime: report,
        projects,
        schema: observe.then_some("hack.projects.observe.v1"),
    };
    if !json {
        return Some(output::stream::write(&signals.status, |out| {
            use std::io::Write;
            let mut sink = io::BufWriter::new(out);
            response.render(&mut sink, details, color)?;
            sink.flush()
        }));
    }
    Some(timings.send(response, observe, &signals.status))
}
