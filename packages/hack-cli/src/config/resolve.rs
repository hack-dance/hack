//! In-process project validation uses the same compiler and two-phase
//! routing probe as the standalone compiler transport. Never acquire primary
//! worktree or global routing inputs before the project asks for them.
use super::*;
use crate::{
    inputs::{self, Authored},
    process::QuitSignals,
    project::Project,
    worktree,
};
use hack_config_compiler::local::{
    self, DocumentRole, ResolveDiagnostic, ResolveRequest, ResolveResult,
};
use std::sync::atomic::AtomicUsize;

pub(crate) fn overlay(raw: &str) -> Option<Option<String>> {
    let value = settings::trim(raw);
    if matches!(
        value.to_ascii_lowercase().as_str(),
        "" | "base" | "default" | "none"
    ) {
        return Some(None);
    }
    settings::valid_overlay_name(value).then(|| Some(value.to_owned()))
}

pub(super) struct Selection {
    pub result: ResolveResult,
    pub request: Option<ResolveRequest>,
    pub primary: Option<std::path::PathBuf>,
    pub input: Value,
    pub root: std::path::PathBuf,
    pub active_home: Option<std::path::PathBuf>,
}

pub(super) fn resolve(request: &ResolveRequest, profiles: &[String]) -> Option<ResolveResult> {
    let bytes = serde_json::to_vec(request).ok()?;
    (bytes.len() <= local::MAX_REQUEST_BYTES).then(|| local::resolve(&bytes, profiles))
}

pub(super) fn prepare(
    cmd: &Invocation,
    profiles: &[String],
    signal: &AtomicUsize,
    active_home: Option<std::path::PathBuf>,
) -> Option<Selection> {
    prepare_branch(cmd, profiles, signal, active_home, None)
}

pub(super) fn prepare_branch(
    cmd: &Invocation,
    profiles: &[String],
    signal: &AtomicUsize,
    active_home: Option<std::path::PathBuf>,
    branch: Option<&str>,
) -> Option<Selection> {
    // Env inspection reports both the configured default and the requested
    // overlay. Resolve the default here and apply its explicit selection later.
    let explicit_overlay = match cmd.value("env").filter(|_| cmd.path.starts_with("config ")) {
        None => None,
        Some(value) => Some(overlay(value)?),
    };
    prepare_selected(cmd, profiles, signal, active_home, branch, explicit_overlay)
}

pub(super) fn prepare_selected(
    cmd: &Invocation,
    profiles: &[String],
    signal: &AtomicUsize,
    active_home: Option<std::path::PathBuf>,
    branch: Option<&str>,
    explicit_overlay: Option<Option<String>>,
) -> Option<Selection> {
    let project = Project::select(cmd).ok()?;
    let start = if cmd.value("project").is_some() {
        project.root.as_path()
    } else {
        Project::input_start(cmd)?
    };
    let authored = Authored::select(&project, start)?;
    prepare_project(
        &project,
        authored,
        signal,
        Options {
            profiles,
            active_home,
            branch,
            explicit_overlay,
            explicit_domain: cmd.value("domain").map(str::to_owned),
        },
    )
}

/// A foreground service command reuses the project's startup selectors
/// even if the configured default overlay has since changed.
pub(super) struct Options<'a> {
    pub profiles: &'a [String],
    pub active_home: Option<std::path::PathBuf>,
    pub branch: Option<&'a str>,
    pub explicit_overlay: Option<Option<String>>,
    pub explicit_domain: Option<String>,
}

pub(super) fn prepare_project(
    project: &Project,
    authored: Authored,
    signal: &AtomicUsize,
    options: Options<'_>,
) -> Option<Selection> {
    let Options {
        profiles,
        active_home,
        branch,
        explicit_overlay,
        explicit_domain,
    } = options;
    let plan = match compile(authored.text.as_bytes(), profiles) {
        CompileResult::Failure { diagnostics, .. } => {
            return Some(Selection {
                input: Value::Null,
                request: None,
                primary: None,
                root: project.root.clone(),
                active_home,
                result: ResolveResult::Failure {
                    transport_version: 1,
                    ok: false,
                    diagnostics: diagnostics
                        .into_iter()
                        .map(|diagnostic| ResolveDiagnostic {
                            document: DocumentRole::Project,
                            diagnostic,
                        })
                        .collect(),
                },
            });
        }
        CompileResult::Success { plan, .. } => plan,
    };
    let input: Value = serde_json::from_str(&authored.text).ok()?;
    let root = &authored.root;
    let inherit = plan.worktree.inherit_local && worktree::enabled();
    let mut linked = if inherit {
        worktree::linked(root, signal)?
    } else {
        None
    };
    let primary = match &linked {
        Some(checkout) => Some(Authored::from_root(&checkout.primary)?),
        None => None,
    };
    let mut request = ResolveRequest {
        request_version: 1,
        primary_local: match &primary {
            Some(p) => p.local()?,
            None => None,
        },
        checkout_local: authored.local()?,
        project: authored.text.clone(),
        explicit_overlay,
        explicit_domain,
        // An explicit branch is part of the compiler identity even if
        // the project has no routes. A routing probe is only for discovery
        // when no instance was selected by the caller.
        global_domain: if branch.is_some() && (plan.routes.is_some() || plan.open.is_some()) {
            inputs::global_domain(active_home.as_deref())?
        } else {
            None
        },
        branch: branch.map(str::to_owned),
        routing_probe: branch.is_none().then_some(true),
    };
    let mut result = resolve(&request, profiles)?;
    if let ResolveResult::Success {
        routing_inputs_required: Some(true),
        local_resolution,
        ..
    } = &result
    {
        request.global_domain = inputs::global_domain(active_home.as_deref())?;
        if local_resolution.auto_branch && worktree::enabled() {
            if !inherit {
                linked = worktree::linked(root, signal)?;
            }
            if let Some(checkout) = &linked {
                request.branch = Some(checkout.branch(root, signal)?);
            }
        }
        request.routing_probe = None;
        result = resolve(&request, profiles)?;
    }
    if !project.unchanged()
        || !authored.unchanged()
        || primary.as_ref().is_some_and(|a| !a.unchanged())
        || linked.is_some_and(|c| !c.unchanged(root, signal))
    {
        return None;
    }
    Some(Selection {
        request: Some(request),
        primary: primary.map(|p| p.root),
        result,
        input,
        root: project.root.clone(),
        active_home,
    })
}

/// Resolve the same open hostname as an authored start. Only the compiler
/// may derive the OAuth alias, and only the selected branch may name it.
/// A rejected plan has no preferred host. An uncertain input must defer.
pub(crate) fn preferred_route_host(
    cmd: &Invocation,
    root: &Path,
    input: &Value,
    signal: &AtomicUsize,
) -> Option<Option<String>> {
    if env::var_os("HACK_CONFIG_COMPILER_BINARY").is_some() {
        return None;
    }
    let home = settings::activated_cli_home().ok()?;
    let branch = cmd.value("branch");
    let selected = prepare_branch(cmd, &[], signal, home, branch)?;
    if selected.root != root {
        return None;
    }
    let ResolveResult::Success {
        plan,
        routing_resolution: Some(routing),
        ..
    } = selected.result
    else {
        return Some(None);
    };
    if selected.input != *input {
        return None;
    }
    if routing.branch.as_deref() != branch
        || !matches!(
            hack_runtime_core::project::native::route_intent(&plan, Some(&routing)),
            Ok(Some(_))
        )
    {
        return Some(None);
    }
    Some(Some(
        routing.open_origin.strip_prefix("https://")?.to_owned(),
    ))
}

pub(super) fn inspect(
    cmd: &Invocation,
    exe: &Path,
    profiles: &[String],
) -> Option<io::Result<ExitCode>> {
    // Validation reads the caller's inputs before activation. Planning
    // consumes the managed home, including its routing policy and journals.
    let active_home = if cmd.path == "config plan" {
        match settings::activated_cli_home() {
            Ok(home) => home,
            Err(message) => {
                return Some(output::failure(
                    cmd.flag("json"),
                    "E_CONFIG_INVALID",
                    message,
                ));
            }
        }
    } else {
        None
    };
    let signals = QuitSignals::listen().ok()?;
    let prepared = prepare(cmd, profiles, &signals.status, active_home);
    if let Some(code) = bundle::interrupted(&signals.status) {
        return Some(Ok(code));
    }
    let selected = prepared?;
    if cmd.path == "config plan" {
        return super::plan::run(selected, cmd.flag("json"), exe, profiles, &signals.status);
    }
    let engine = if matches!(selected.result, ResolveResult::Failure { .. }) {
        Engine::Compose // Engine selection is irrelevant for a compiler error.
    } else {
        match selected_engine(Some((&selected.input, &selected.root))) {
            Some(engine) => engine,
            None => {
                let message = checked_engine(Some(&selected.input))?.err()?;
                return Some(super::error(
                    cmd.flag("json"),
                    "E_CONFIG_INVALID",
                    message,
                    &[],
                ));
            }
        }
    };
    let admission = admission(engine, exe)?;
    let launcher = launcher::display_name(exe)?;
    if let Some(failure) = bundle::check(exe, cmd.flag("json"), &signals.status) {
        return Some(failure);
    }
    Some(report(
        Validation::Project(selected.result),
        engine,
        &launcher,
        cmd.flag("json"),
        admission,
        Some((&selected.input, &selected.root)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_overlays_preserve_base_aliases_and_never_coerce_a_bad_name() {
        assert_eq!(overlay(" DEFAULT "), Some(None));
        assert_eq!(overlay("\u{feff}qa-2 "), Some(Some("qa-2".to_owned())));
        for bad in ["QA", "foo--bar", "secret=foo", "-", "a-", "a_b"] {
            assert!(overlay(bad).is_none());
        }
        assert!(overlay(&"a".repeat(129)).is_none());
    }
}
