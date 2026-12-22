//! The candidate chooses Native by default. A saved Compose launch,
//! matching containers or labelled volumes keep a legacy project on
//! Compose. Do this read before activating either of the candidate homes.
use super::*;

// A receipt selects the home whose retained state matters for inventory.
// Validate any ambient override only if Native wins. Compose must remain
// usable without activating either receipt-owned home.
pub(super) fn inventory_home() -> Option<PathBuf> {
    if settings::pending_candidate()
        && let Some(home) = env::var_os("HACK_CANDIDATE_NATIVE_HOME")
    {
        return Path::new(&home).is_absolute().then(|| PathBuf::from(home));
    }
    crate::native::selected_home()
}

fn inventory(
    cmd: &Invocation,
    project: &Project,
    home: &Path,
    doc: &serde_json::Value,
) -> Option<Result<bool, Refusal>> {
    let Some(state) = native_state(project, home) else {
        return Some(Err(Refusal::Recovery));
    };
    let present = match crate::compose::evidence(cmd, project, true, false)? {
        Ok(present) => present,
        Err(Refusal::Inventory { .. }) => return Some(Err(Refusal::CandidateInventory)),
        Err(error) => return Some(Err(error)),
    };
    // A config read uses the caller's settings selector. Starts also bind
    // the exact registration for the later runtime operation.
    let current = if cmd.path == "config get" {
        Project::select(cmd).ok()?
    } else {
        Project::select_direct(cmd)?
    };
    if !project.unchanged()
        || current != *project
        || native_state(project, home) != Some(state)
        || crate::compose::Compose::settings(project, project.engine_origin(cmd))? != *doc
        || config::configured_engine(Some(doc))?.is_some()
    {
        return Some(Err(Refusal::Recovery));
    }
    if present && state == NativeState::Project {
        return Some(Err(Refusal::Both));
    }
    Some(Ok(present))
}

/// Inspect legacy data for an unpinned candidate config read. The
/// receipt's home matters even when an ambient override would conflict.
pub(crate) fn has_compose_data(
    cmd: &Invocation,
    project: &Project,
) -> Option<Result<bool, Refusal>> {
    let doc = crate::compose::Compose::settings(project, project.origin(cmd))?;
    inventory(cmd, project, &inventory_home()?, &doc)
}

// Unlike standard host and diagnostic commands, a pending candidate
// selects an engine before choosing the CLI and Native homes.
pub(crate) fn project_engine(cmd: &Invocation) -> Option<Result<config::Engine, Refusal>> {
    use config::{Engine, legacy};
    if settings::var("HACK_RUNTIME_BACKEND")? == "native" {
        return Some(Ok(Engine::Native));
    }
    let start = Project::input_start(cmd)?.canonicalize().ok()?;
    match legacy::discover(&start)? {
        legacy::Family::Absent => Some(Ok(config::selected_engine(None)?)),
        legacy::Family::Conflict => None,
        legacy::Family::Native => {
            let project = Project::select_direct(cmd)?;
            let input = Authored::select(&project, &start)?;
            let doc = hack_config_compiler::read_document(input.text.as_bytes()).ok()?;
            doc.as_object()?;
            let engine = config::selected_engine(Some((&doc, &project.root)))?;
            (input.unchanged() && project.unchanged()).then_some(Ok(engine))
        }
        legacy::Family::Compose(project) => {
            let doc = crate::compose::Compose::settings(&project, &start)?;
            if let Some(engine) = config::configured_engine(Some(&doc))? {
                return project.unchanged().then_some(Ok(engine));
            }
            Some(
                inventory(cmd, &project, &inventory_home()?, &doc)?.map(|present| {
                    if present {
                        Engine::Compose
                    } else {
                        Engine::Native
                    }
                }),
            )
        }
    }
}

pub(super) fn prepare(cmd: &Invocation, exe: &Path) -> Option<Result<(), Refusal>> {
    let compose_only = crate::compose::legacy_commands::requires_compose(&cmd.path);
    // Inventory must also protect a Compose start in a build that has
    // no linked Direct VM lifecycle implementation.
    let lifecycle = matches!(cmd.path.as_str(), "up" | "restart" | "down" | "pull");
    if !(NativeProject::Legacy.supports(&cmd.path)
        || lifecycle
        || existing_init(cmd)
        || compose_only)
        || (compose_only && outside_project(cmd)?)
        || cmd.value("expect-compose-project").is_some()
    {
        return Some(Ok(()));
    }
    let project = Project::select_direct(cmd)?;
    let start = project.engine_origin(cmd);
    if Authored::select(&project, start).is_some() {
        return Some(Ok(()));
    }
    let doc = crate::compose::Compose::settings(&project, start)?;
    if config::configured_engine(Some(&doc))?.is_some() {
        return Some(Ok(()));
    }
    let home = if compose_only {
        inventory_home()?
    } else {
        crate::native::selected_home()?
    };
    let present = match inventory(cmd, &project, &home, &doc)? {
        Ok(value) => value,
        Err(error) => return Some(Err(error)),
    };
    let binding = Binding {
        runtime: if present {
            Runtime::Compose
        } else if compose_only {
            Runtime::NativeRefusal
        } else {
            Runtime::Native(crate::native::bundled(exe)?)
        },
        target: NativeProject::Legacy,
        home,
        project,
        reason: if present { "compose_data" } else { "eligible" },
    };
    BINDING.set(binding).ok()?;
    Some(Ok(()))
}

pub(crate) fn compose(cmd: &Invocation) -> Option<config::Engine> {
    let binding = BINDING.get()?;
    let project = Project::select_direct(cmd)?;
    if binding.project != project || !matches!(binding.runtime, Runtime::Compose) {
        return None;
    }
    selected(&project.root)?.filter(|e| *e == config::Engine::Compose)
}
