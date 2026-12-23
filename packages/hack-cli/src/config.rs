//! File and project validation link the same deterministic compiler used by
//! the standalone adapter. A file request never discovers a project.
mod access;
mod bundle;
mod diagnostics;
mod edit;
pub(crate) use diagnostics::native_check;
#[cfg(any(test, target_os = "macos"))]
pub(crate) use edit::Edit as ConfigEdit;
pub(crate) mod editor;
mod environment;
pub(crate) use environment::{HookBatch, missing_environment_input};
pub(crate) mod environment_name;
pub(crate) use environment::migration::snapshot_overlays;
pub(crate) use environment::{audit_layers, layer_problems};
pub(crate) mod images;
pub(crate) mod init;
mod invocation;
pub(crate) mod legacy;
pub use access::{get, set};
pub(crate) use environment::layers::{preflight_env_names, project_env_metadata};
pub(crate) use environment::{
    BackendPurpose, daemon_auto_start, file_backend, login_wait, managed_ignore,
};
pub use environment::{
    ExecutionEnv, HostEnv, add_overlay, apply, backend_status, backend_use, environment_menu,
    hydrate, inspect_environment, list_overlays, materialize, migrate, mutate_environment, protect,
    repair,
};
pub(crate) use environment::{
    available_overlays, compose_primary, layers::variable as env_variable, legacy_default,
};
pub(crate) use environment::{materialized_state, migration::ignored_dotenv};
pub use init::init;
pub use invocation::current_engine;
pub(crate) use resolve::{overlay, preferred_route_host};
pub(crate) mod import;
mod plan;
pub(crate) use plan::service::{GraphError, GraphPlan, ServicePlan, needs_file_delivery};
mod resolve;
pub(crate) mod routes;

use crate::{cli::Invocation, launcher, output, settings};
use hack_config_compiler::{
    CompileResult, MAX_INPUT_BYTES, compile,
    model::{Plan, Readiness},
};
use hack_config_compiler::{
    local::{LocalResolution, ResolveResult},
    routing::RoutingResolution,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{env, io, path::Path, process::ExitCode};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Engine {
    Compose,
    Native,
}

pub(crate) fn selected_engine(project: Option<(&Value, &Path)>) -> Option<Engine> {
    let configured = configured_engine(project.map(|(doc, _)| doc))?;
    if let Some((_, root)) = project
        && let Some(choice) = crate::standard::selected(root)?
    {
        return configured.is_none().then_some(choice);
    }
    if let Some(engine) = configured {
        return Some(engine);
    }
    if settings::pending_candidate() {
        if let Some((_, root)) = project {
            crate::saved::no_compose_store(root)?;
        }
        return Some(Engine::Native);
    }
    Some(Engine::Compose)
}

/// An absent setting leaves the default to the invocation. A pinned
/// Compose listing and an unbound candidate have different defaults.
pub(crate) fn local_control(value: &serde_json::Value) -> Option<()> {
    // Local presentation and daemon preferences do not change Compose
    // target selection or the layout of the secret store.
    for (key, setting) in value.as_object()? {
        match key.as_str() {
            "secrets" | "usage" | "tui" if setting.is_object() => (),
            "daemon"
                if setting
                    .as_object()?
                    .keys()
                    .all(|k| k == "autoStart" && setting[k].is_boolean()) => {}
            _ => return None,
        }
    }
    Some(())
}

pub(crate) fn configured_engine(project: Option<&Value>) -> Option<Option<Engine>> {
    checked_engine(project)?.ok()
}

/// Global commands own invalid engine diagnostics before adopting a candidate
/// home. Project commands have a separate settings owner for these errors.
pub(crate) fn checked_engine(
    project: Option<&Value>,
) -> Option<Result<Option<Engine>, &'static str>> {
    match settings::var("HACK_RUNTIME_BACKEND")?.as_str() {
        "native" => return Some(Ok(Some(Engine::Native))),
        "compose" => return Some(Ok(Some(Engine::Compose))),
        _ => {}
    }
    if let Some(runtime) = project.and_then(|p| p.get("runtime"))
        && let Some(value) = runtime.as_object()?.get("engine")
    {
        return match value.as_str() {
            Some("native") => Some(Ok(Some(Engine::Native))),
            Some("compose") => Some(Ok(Some(Engine::Compose))),
            _ => Some(Err("runtime.engine must be compose or native.")),
        };
    }
    let path = settings::config_path()?;
    let value = match settings::read_regular(&path, MAX_INPUT_BYTES) {
        Ok(input) => serde_json::from_slice::<Value>(&input).ok()?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Value::Null,
        Err(_) => return None,
    };
    match value
        .get("runtime")
        .and_then(|runtime| runtime.get("engine"))
    {
        Some(Value::String(v)) if v == "native" => Some(Ok(Some(Engine::Native))),
        Some(Value::String(v)) if v == "compose" => Some(Ok(Some(Engine::Compose))),
        None => Some(Ok(None)),
        Some(_) => Some(Err("runtime.engine must be compose or native.")),
    }
}

/// Both validate and startup report the same selected check. Services
/// precede jobs, then each group is in workload-name order.
pub(crate) struct UnsupportedCheck {
    kind: &'static str,
    name: String,
    check: &'static str,
}

impl UnsupportedCheck {
    const CODE: &'static str = "E_COMPOSE_READINESS_UNSUPPORTED";

    fn pointer(&self) -> String {
        format!("/{}s/{}/readiness", self.kind, self.name)
    }

    fn detail(&self) -> Value {
        json!({"code":Self::CODE,"workload":self.name,"workload_kind":self.kind,"pointer":format!("{}/kind",self.pointer()),"field":"readiness.kind","value":self.check})
    }

    fn sentence(&self, kind: &str) -> String {
        format!(
            r#"{kind} {} sets readiness.kind "{}", which the Compose backend does not run: only "exec" readiness, a command run inside the container, works there"#,
            self.name, self.check
        )
    }

    pub(crate) fn refusal(&self, launcher: &str) -> (String, Value) {
        let kind = if self.kind == "service" {
            "Service"
        } else {
            "Job"
        };
        let message = format!(
            "{}. Change {} to an exec check, check it with {launcher} config validate, then run {launcher} up again. No engine operation ran.",
            self.sentence(kind),
            self.pointer()
        );
        (
            message,
            json!({"native_compose_render_refusal":self.detail()}),
        )
    }
}

pub(crate) fn unsupported_checks(plan: &Plan) -> impl Iterator<Item = UnsupportedCheck> + '_ {
    [("service", &plan.services), ("job", &plan.jobs)]
        .into_iter()
        .flat_map(|(kind, workloads)| {
            workloads.iter().filter_map(move |(name, workload)| {
                let check = match workload.readiness {
                    Some(Readiness::Http { .. }) => "http",
                    Some(Readiness::Tcp { .. }) => "tcp",
                    Some(Readiness::Exec { .. }) | None => return None,
                };
                Some(UnsupportedCheck {
                    kind,
                    name: name.clone(),
                    check,
                })
            })
        })
}

fn compose_preview(plan: &Plan, launcher: &str) -> Option<Value> {
    let mut issues = vec![];
    let mut clauses = vec![];
    for issue in unsupported_checks(plan) {
        clauses.push(issue.sentence(issue.kind));
        issues.push(issue.detail());
    }
    if issues.is_empty() {
        return None;
    }
    let code = UnsupportedCheck::CODE;
    let message = format!(
        "This project will not start on the Compose backend yet: {}. {launcher} up refuses it with E_NATIVE_PROJECT_UNSUPPORTED ({code}).",
        clauses.join("; and ")
    );
    Some(json!({"supported":false,"code":code,"unsupported":issues,"message":message}))
}

fn error(
    machine: bool,
    code: &str,
    message: &str,
    images: &[images::Refusal<'_>],
) -> io::Result<ExitCode> {
    if machine {
        #[derive(Serialize)]
        struct Report {
            transport_version: u8,
            ok: bool,
            error: Value,
        }
        let mut error = json!({"code":code,"message":message});
        if !images.is_empty() {
            error["images"] = json!(images);
        }
        output::text(&serde_json::to_string(&Report {
            transport_version: 1,
            ok: false,
            error,
        })?)?;
    } else {
        output::diagnostic(&format!("{code}: {message}"));
    }
    Ok(ExitCode::FAILURE)
}

#[derive(Serialize)]
#[serde(untagged)]
enum Validation {
    File(CompileResult),
    Project(ResolveResult),
}

fn diagnostic_line(d: &hack_config_compiler::Diagnostic, role: &str) -> io::Result<String> {
    let pointer = if d.pointer.is_empty() {
        "/"
    } else {
        &d.pointer
    };
    Ok(format!(
        "{role}{} {} ({}:{}): {}",
        d.code,
        serde_json::to_string(pointer)?,
        d.line,
        d.column,
        d.message
    ))
}

fn diagnostic(d: &hack_config_compiler::Diagnostic, role: &str) -> io::Result<()> {
    output::diagnostic(&diagnostic_line(d, role)?);
    Ok(())
}

/// Use the validator's source roles and escaped pointers. Keep the full
/// machine list even when the lifecycle message elides later errors.
pub(crate) fn start_diagnostics(
    project: &crate::project::Project,
    launcher: &str,
    signal: &std::sync::atomic::AtomicUsize,
) -> Option<(String, Value)> {
    let resolved = resolve::prepare_project(
        project,
        crate::inputs::Authored::from_root(&project.root)?,
        signal,
        resolve::Options {
            profiles: &[],
            active_home: None,
            branch: None,
            explicit_overlay: None,
            explicit_domain: None,
        },
    )?;
    let ResolveResult::Failure { diagnostics, .. } = resolved.result else {
        return None;
    };
    lifecycle_diagnostics(&diagnostics, launcher)
}
pub(crate) fn command_diagnostics(
    cmd: &Invocation,
    project: &crate::project::Project,
    launcher: &str,
    signal: &std::sync::atomic::AtomicUsize,
) -> Option<(String, Value)> {
    if std::env::var_os("HACK_CONFIG_COMPILER_BINARY").is_some() {
        return None;
    }
    let profiles: Vec<_> = cmd
        .value("profile")
        .unwrap_or_default()
        .split(',')
        .map(settings::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    let explicit_overlay = match cmd.value("env") {
        None => None,
        Some(raw) => Some(resolve::overlay(raw)?),
    };
    let resolved = resolve::prepare_project(
        project,
        crate::inputs::Authored::from_root(&project.root)?,
        signal,
        resolve::Options {
            profiles: &profiles,
            active_home: settings::activated_cli_home().ok()?,
            branch: None,
            explicit_overlay,
            explicit_domain: None,
        },
    )?;
    let ResolveResult::Failure { diagnostics, .. } = resolved.result else {
        return None;
    };
    if let Some(message) = diagnostics
        .iter()
        .find_map(|d| environment_name::refusal(&d.diagnostic))
    {
        return Some((
            message,
            serde_json::json!({"reason":"environment_name_not_portable"}),
        ));
    }
    let (lines, diagnostics) = lifecycle_diagnostics(&diagnostics, launcher)?;
    Some((
        format!(
            "The project file does not validate, so nothing was started or changed:\n{lines}\nFix the file, check it with {launcher} config validate, then run the command again."
        ),
        serde_json::json!({"diagnostics":diagnostics}),
    ))
}
fn lifecycle_diagnostics(
    diagnostics: &[hack_config_compiler::local::ResolveDiagnostic],
    launcher: &str,
) -> Option<(String, Value)> {
    if diagnostics.is_empty() {
        return None;
    }
    let mut lines = Vec::new();
    for d in diagnostics.iter().take(10) {
        let role = format!("{} ", symbol(d.document).ok()?);
        let line = diagnostic_line(&d.diagnostic, &role).ok()?;
        lines.push(format!("  {line}"));
    }
    let rest = diagnostics.len() - lines.len();
    if rest > 0 {
        lines.push(format!(
            "  ... and {rest} more; {launcher} config validate lists them all."
        ))
    }
    Some((lines.join("\n"), serde_json::to_value(diagnostics).ok()?))
}

fn symbol(value: impl Serialize) -> io::Result<String> {
    serde_json::to_value(value)?
        .as_str()
        .map(str::to_owned)
        .ok_or(io::ErrorKind::InvalidData.into())
}

fn selection(local: &LocalResolution) -> io::Result<()> {
    output::text(&format!(
        "Selected env: {} ({}). Local resolution hash: {}",
        local.overlay.as_deref().unwrap_or("base"),
        symbol(&local.origin)?,
        local.resolution_hash
    ))
}

fn routes(r: &RoutingResolution) -> io::Result<()> {
    output::text(&format!(
        "Routing preview: {}. Domain: {} ({}). DNS and TLS are not checked.",
        r.open_origin,
        r.domain,
        symbol(r.domain_origin)?
    ))?;
    let mut source = String::new();
    if let Some(host) = &r.overridden_dev_host {
        source = format!(
            "Project origin: {} from routes.origin, which wins over dev_host {host}.",
            r.project_origin
        );
    } else if let Some(key) = &r.project_origin_source
        && symbol(key)? == "dev_host"
    {
        source = format!("Project origin: {} from dev_host.", r.project_origin);
    }
    if let Some(alias) = &r.derived_oauth_alias {
        source.push_str(&format!(" OAuth alias: {alias} from oauth, as in v4."));
    }
    if !source.is_empty() {
        output::text(source.trim_start())?;
    }
    Ok(())
}

fn routing_preview(plan: &Plan, routing: Option<&RoutingResolution>) -> io::Result<()> {
    if let Some(route) = routing {
        routes(route)?;
    } else if let Some(host) = &plan.dev_host {
        output::text(&format!(
            "dev_host {host} sets HACK_DEV_HOST; no routes are declared, so nothing is served at it."
        ))?;
    }
    Ok(())
}

/// The launcher checks only whole safe integers. Invalid project values
/// remain the compiler's responsibility when a new generation starts.
pub(crate) fn authored_timeout(doc: &Value) -> Option<i64> {
    doc.pointer("/native/startTimeoutSeconds")
        .and_then(Value::as_f64)
        .filter(|v| v.fract() == 0.0 && v.abs() <= 9_007_199_254_740_991.0)
        .map(|v| v as i64)
}

pub(crate) fn timeout_over_cap(doc: &Value, host_timeout: bool) -> Option<String> {
    let seconds = authored_timeout(doc)?;
    (!host_timeout && seconds > 300).then(||format!(
        "native.startTimeoutSeconds is {seconds} seconds; a native-format project on the native engine supports at most 300 seconds."
    ))
}

/// Validation and repeat starts explain the same settings, including explicit
/// defaults. The caller owns the output stream and any logger prefix.
pub(crate) fn settings_notes(doc: &Value, engine: Engine, host_timeout: bool) -> Vec<String> {
    let backend = if engine == Engine::Compose {
        "the Compose backend"
    } else {
        "the native engine"
    };
    let unapplied = |key: &str| {
        format!("{key} is set, not applied by {backend} for a native-format project yet.")
    };
    let mut lines = Vec::new();
    for key in ["internal", "logs"] {
        if doc.get(key).is_some() {
            lines.push(unapplied(key));
        }
    }
    if authored_timeout(doc).is_some() {
        if engine == Engine::Compose {
            lines.push(unapplied("native.startTimeoutSeconds"));
        } else if host_timeout {
            lines.push(
                "native.startTimeoutSeconds is set, but HACK_COMPOSE_STARTUP_TIMEOUT_MS wins for this invocation.".into(),
            );
        } else if let Some(problem) = timeout_over_cap(doc, host_timeout) {
            lines.push(format!("{problem} hack up refuses it."));
        }
    }
    lines
}

fn report(
    result: Validation,
    engine: Engine,
    launcher: &str,
    machine: bool,
    admit: bool,
    document: Option<(&Value, &Path)>,
) -> io::Result<ExitCode> {
    let (plan, hash, local, routing) = match &result {
        Validation::File(CompileResult::Failure { diagnostics, .. }) => {
            if machine {
                output::json(&result)?;
            } else {
                for d in diagnostics {
                    diagnostic(d, "")?;
                }
            }
            return Ok(ExitCode::FAILURE);
        }
        Validation::Project(ResolveResult::Failure { diagnostics, .. }) => {
            if machine {
                output::json(&result)?;
            } else {
                for d in diagnostics {
                    diagnostic(&d.diagnostic, &format!("{} ", symbol(d.document)?))?;
                }
            }
            return Ok(ExitCode::FAILURE);
        }
        Validation::File(CompileResult::Success {
            plan,
            semantic_hash,
            ..
        }) => (plan, semantic_hash, None, None),
        Validation::Project(ResolveResult::Success {
            plan,
            semantic_hash,
            local_resolution,
            routing_resolution,
            ..
        }) => (
            plan,
            semantic_hash,
            Some(local_resolution),
            routing_resolution.as_deref(),
        ),
    };
    let (native_start, compose_start) = match engine {
        Engine::Compose => (None, compose_preview(plan, launcher)),
        Engine::Native => {
            let refused = images::inspect(plan, admit);
            if let Some(first) = refused.first() {
                return error(machine, first.code, &images::message(&refused), &refused);
            }
            (
                routes::preview(plan, routing, document.map(|(_, root)| root)),
                None,
            )
        }
    };
    if machine {
        #[derive(Serialize)]
        struct Report<'a> {
            #[serde(flatten)]
            result: &'a Validation,
            #[serde(skip_serializing_if = "Option::is_none")]
            native_start: Option<Value>,
            #[serde(skip_serializing_if = "Option::is_none")]
            compose_start: Option<Value>,
        }
        output::json(Report {
            result: &result,
            native_start,
            compose_start,
        })?;
    } else {
        output::text(&format!(
            "Native configuration is valid. Semantic hash: {hash}"
        ))?;
        if let Some(local) = local {
            selection(local)?;
        }
        routing_preview(plan, routing)?;
        if let Some(preview) = native_start.or(compose_start)
            && let Some(line) = preview["message"].as_str()
        {
            output::text(line)?;
        }
        if let Some((input, _)) = document {
            for line in settings_notes(
                input,
                engine,
                env::var_os("HACK_COMPOSE_STARTUP_TIMEOUT_MS").is_some(),
            ) {
                output::text(&line)?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn admission(engine: Engine, exe: &Path) -> Option<bool> {
    if engine == Engine::Compose {
        return Some(false);
    }
    let override_path = settings::var("HACK_NATIVE_BINARY")?;
    let custom = !override_path.is_empty() && !settings::pending_candidate();
    let runtime = crate::native::bundled(exe);
    if custom && runtime.is_none() {
        return None;
    }
    Some(runtime.is_some() && (custom || cfg!(all(target_os = "macos", target_arch = "aarch64"))))
}

pub fn inspect(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    let invalid = |message: &str| Some(output::usage(cmd.flag("json"), &cmd.path, message));
    if cmd.flag("stdin") {
        return None;
    }
    if cmd.value("branch").is_some() {
        return invalid("--branch requires --stdin with a JSON config patch on stdin.");
    }
    if let Some(file) = cmd.value("file") {
        if settings::trim(file).is_empty() {
            return invalid("Native file paths must not be empty.");
        }
        if ["path", "env", "domain"]
            .iter()
            .any(|key| cmd.value(key).is_some())
        {
            return invalid(
                "--file validates one document and cannot be combined with --path or --env or --domain.",
            );
        }
    }
    let profiles = cmd
        .value("profile")
        .into_iter()
        .flat_map(|v| v.split(','))
        .map(|v| settings::trim(v).to_owned())
        .collect::<Vec<_>>();
    if profiles.iter().any(String::is_empty) {
        return invalid("Native profile names must not be empty.");
    }
    if cmd.value("file").is_none()
        && let Some(result) = legacy::inspect(cmd)?
    {
        return Some(result);
    }
    if env::var_os("HACK_CONFIG_COMPILER_BINARY").is_some() {
        return None;
    }
    let Some(file) = cmd.value("file") else {
        return resolve::inspect(cmd, exe, &profiles);
    };
    let engine = selected_engine(None)?;
    let admit = admission(engine, exe)?;
    let launcher = launcher::display_name(exe)?;
    let machine = cmd.flag("json");
    Some(
        match settings::read_regular(Path::new(file), MAX_INPUT_BYTES) {
            Ok(bytes) => {
                let signals = crate::process::QuitSignals::listen().ok()?;
                if let Some(failure) = bundle::check(exe, machine, &signals.status) {
                    return Some(failure);
                }
                let result = compile(&bytes, &profiles);
                if let Some(code) = bundle::interrupted(&signals.status) {
                    return Some(Ok(code));
                }
                report(
                    Validation::File(result),
                    engine,
                    &launcher,
                    machine,
                    admit,
                    None,
                )
            }
            Err(e) => error(
                machine,
                "E_CONFIG_INPUT",
                if e.kind() == io::ErrorKind::InvalidData {
                    "Native configuration must be a bounded regular file."
                } else {
                    "Cannot read the selected native configuration."
                },
                &[],
            ),
        },
    )
}

pub(crate) fn domain(value: &str) -> bool {
    value.len() <= 253
        && (value == "hack" || value.contains('.'))
        && value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        && value
            .rsplit('.')
            .next()
            .is_some_and(|last| !last.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn save_logging(
    path: &std::path::Path,
    enabled: bool,
    signal: &std::sync::atomic::AtomicUsize,
    current: impl Fn() -> Option<()>,
) -> Option<String> {
    let mut edit = edit::Edit::read(path)?;
    edit.put(
        &["logging".into(), "enabled".into()],
        crate::output::Item::Bool(enabled),
    )
    .ok()?;
    let text = edit.encode()?;
    edit.file.publish(&text, signal, current).ok()?;
    Some(text)
}

#[cfg(test)]
mod diagnostic_tests {
    use super::lifecycle_diagnostics;
    use hack_config_compiler::{
        Diagnostic,
        local::{DocumentRole, ResolveDiagnostic},
    };
    #[test]
    fn lifecycle_summary_caps_text_and_keeps_each_machine_diagnostic() {
        let diagnostics: Vec<_> = (1..=13)
            .map(|n| ResolveDiagnostic {
                document: DocumentRole::Project,
                diagnostic: Diagnostic::new("unknown_field", &format!("/field{n}"), n, 2),
            })
            .collect();
        let (lines, summary) = lifecycle_diagnostics(&diagnostics, "hack").unwrap();
        assert_eq!(lines.matches("  project ").count(), 10);
        assert!(lines.ends_with("... and 3 more; hack config validate lists them all."));
        assert!(!lines.contains("/field11"));
        assert_eq!(summary.as_array().unwrap().len(), 13);
        assert_eq!(summary[12]["pointer"], "/field13");
        assert_eq!(summary[12]["line"], 13);
    }
}
