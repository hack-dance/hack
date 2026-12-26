//! Project route diagnostics use the runtime's actual admission decision.
//! This is an offline observation. It neither opens a port nor changes trust.
use super::*;
use crate::native::https::{self, Https};
use hack_config_compiler::routing::{HttpProtocol, OpenPreferenceOrigin};
use hack_runtime_core::project::native::route_intent;

const OPEN: &str =
    "it sets open, which the native engine does not support for a native-format project";
const OTHER: &str = "its route is not a shape the native engine serves yet (one HTTP route on the project hostname, on an HTTPS origin with the default port, to a port of one of the project's services)";

fn configured(root: &Path, name: &str) -> Option<bool> {
    let home = || {
        if settings::pending_candidate() {
            Some(settings::home()?.join("native-runtime"))
        } else {
            settings::native_home()
        }
    };
    match https::select(root, Some(name), home)? {
        Https::Port(_) => Some(true),
        Https::Absent => Some(false),
        Https::Invalid => None,
    }
}

fn problems(
    plan: &Plan,
    routing: &RoutingResolution,
    branch: Option<&str>,
    https: impl FnOnce() -> Option<bool>,
) -> Vec<&'static str> {
    let Some(routes) = &plan.routes else {
        return Vec::new();
    };
    let mut reasons = Vec::new();
    if routes.http.len() > 1 {
        reasons.push("it has more than one HTTP route, and the native engine serves one route yet");
    }
    if !routes.aliases.is_empty() || routes.oauth_alias.is_some() {
        reasons.push("it sets routes.aliases or routes.oauth_alias, and the only alias served yet is the one oauth.enabled derives");
    }
    if plan.open.is_none()
        && !matches!(
            routing.open_preference_origin,
            OpenPreferenceOrigin::Default
        )
    {
        reasons.push("this checkout has a local open preference, which is not supported yet");
    }
    if routing.branch.as_deref() != branch {
        reasons.push("its branch instance comes from this linked worktree, not from hack up --branch, and only an instance named with --branch is served with a route yet");
    }
    if routes.http.len() > 1 {
        return reasons;
    }
    let (Some((name, route)), Some((key, target))) = (
        routes.http.first_key_value(),
        routing.routes.first_key_value(),
    ) else {
        reasons.push(OTHER);
        return reasons;
    };
    if route.hostname != "project" {
        reasons.push(
            "its route is on a hostname other than the project hostname, which is not served yet",
        );
    }
    if !matches!(route.protocol, HttpProtocol::Http)
        || !matches!(target.protocol, HttpProtocol::Http)
    {
        reasons.push("its route's service port is HTTPS, and only a plain-HTTP port is served yet");
    }
    let https_origin = target.origin.strip_prefix("https://").is_some_and(|host| {
        hack_runtime_core::provider::publication::normalize_hostname(host)
            .is_ok_and(|normalized| normalized == host)
    });
    let admitted = matches!(route_intent(plan, Some(routing)), Ok(Some(_)));
    if name != key
        || target.origin != routing.project_origin
        || !https_origin
        || !plan.services.contains_key(&target.service)
        || (!admitted && reasons.is_empty() && plan.open.is_none())
    {
        reasons.push(OTHER);
    }
    if admitted && reasons.is_empty() && https() == Some(false) {
        reasons.push("its route needs native HTTPS, which is not configured on this machine");
    }
    reasons
}

pub(super) fn preview(
    plan: &Plan,
    resolution: Option<&RoutingResolution>,
    root: Option<&Path>,
) -> Option<Value> {
    let mut titles = Vec::new();
    let mut reasons = if let (Some(routing), Some(root)) = (resolution, root) {
        problems(plan, routing, None, || configured(root, &plan.name))
    } else {
        Vec::new()
    };
    if !reasons.is_empty() {
        titles.push("routes");
    }
    if plan.open.is_some() {
        titles.push("open");
        reasons.push(OPEN);
    }
    if reasons.is_empty() {
        return None;
    }
    let message = format!(
        "This project will not start on the native engine yet: {}. hack up refuses it with E_NATIVE_PROJECT_UNSUPPORTED (native_graph_subset).",
        reasons.join("; and ")
    );
    Some(
        json!({"supported":false,"code":"native_graph_subset","unsupported":titles,"message":message}),
    )
}

const NO_ROUTE: &str = "This project has no HTTP route, so it has no address to open. Add one under routes.http in the project configuration.";
const BAD_TARGET: &str = "For a native-format project on the native engine, hack open takes no target or the name of the project's route. Values omitted.";

#[derive(Debug, PartialEq)]
pub(crate) struct Endpoint {
    pub root: std::path::PathBuf,
    pub dev: String,
    pub target: u16,
    pub service: String,
    pub url: String,
}

impl Endpoint {
    /// Only automatic dev-host opens can change origin. OAuth and explicit
    /// preferences keep the URL the compiler selected.
    pub(crate) fn local_alias(&self, cmd: &Invocation) -> Option<String> {
        (cmd.value("prefer").unwrap_or("auto") == "auto"
            && url::Url::parse(&self.url).ok()?.host_str()? == self.dev)
            .then(|| hack_runtime_core::project::localhost::alias(&self.service, &self.dev))?
    }
}

pub(crate) enum Refusal {
    Usage(&'static str),
    Unsupported(String),
    Invalid,
}

impl Refusal {
    pub(crate) fn print(&self, json: bool) -> io::Result<ExitCode> {
        match self {
            Self::Usage(msg) => output::usage(json, "open", msg),
            Self::Unsupported(msg) => output::failure(json, "E_NATIVE_PROJECT_UNSUPPORTED", msg),
            Self::Invalid => output::failure(
                json,
                "E_CONFIG_INVALID",
                "The project configuration is not valid. Run hack config validate to see why. Values omitted.",
            ),
        }
    }
}

/// Opening an authored route depends on the compiler's current resolution,
/// even before installation or after a stop. A saved address cannot choose it.
pub(crate) fn endpoint(
    cmd: &Invocation,
    signal: &std::sync::atomic::AtomicUsize,
) -> Option<Result<Endpoint, Refusal>> {
    selected_endpoint(cmd, signal, &[], None)
}

pub(crate) fn selected_endpoint(
    cmd: &Invocation,
    signal: &std::sync::atomic::AtomicUsize,
    profiles: &[String],
    overlay: Option<Option<String>>,
) -> Option<Result<Endpoint, Refusal>> {
    if env::var_os("HACK_CONFIG_COMPILER_BINARY").is_some() {
        return None;
    }
    let branch = cmd.value("branch");
    let selected = resolve::prepare_selected(
        cmd,
        profiles,
        signal,
        settings::activated_cli_home().ok()?,
        branch,
        overlay,
    )?;
    resolve_endpoint(
        selected,
        branch,
        cmd.value("prefer").unwrap_or("auto"),
        settings::trim(cmd.value("@target").unwrap_or_default()),
    )
}

/// A registry observation has no current project on the command line.
/// Bind the actual checkout and the saved launch selectors explicitly.
pub(crate) fn registered_endpoint(
    project: &crate::project::Project,
    signal: &std::sync::atomic::AtomicUsize,
    profiles: &[String],
    overlay: Option<String>,
) -> Option<Endpoint> {
    if env::var_os("HACK_CONFIG_COMPILER_BINARY").is_some() {
        return None;
    }
    let selected = resolve::prepare_project(
        project,
        crate::inputs::Authored::from_root(&project.root)?,
        signal,
        resolve::Options {
            profiles,
            active_home: settings::activated_cli_home().ok()?,
            branch: None,
            explicit_overlay: Some(overlay),
            explicit_domain: None,
        },
    )?;
    resolve_endpoint(selected, None, "auto", "")?.ok()
}

fn resolve_endpoint(
    selected: resolve::Selection,
    branch: Option<&str>,
    preference: &str,
    target: &str,
) -> Option<Result<Endpoint, Refusal>> {
    let root = selected.root;
    if selected_engine(Some((&selected.input, &root)))? != Engine::Native {
        return None;
    }
    let ResolveResult::Success {
        plan,
        routing_resolution,
        ..
    } = selected.result
    else {
        return Some(Err(Refusal::Invalid));
    };
    let name = plan.routes.as_ref().and_then(|r| r.http.keys().next());
    let https = if name.is_some() {
        https::select(&root, Some(&plan.name), crate::native::selected_home)?
    } else {
        Https::Absent
    };
    if https == Https::Invalid {
        return None;
    }
    if !matches!(preference, "dev" | "alias" | "auto") {
        return Some(Err(Refusal::Usage(
            "--prefer must be 'auto', 'alias', or 'dev'",
        )));
    }
    let Some(name) = name else {
        return Some(Err(Refusal::Unsupported(NO_ROUTE.into())));
    };
    let routing = routing_resolution?;
    let mut reasons = problems(&plan, &routing, branch, || Some(https != Https::Absent));
    if plan.open.is_some() {
        reasons.push(OPEN);
    }
    if !reasons.is_empty() {
        return Some(Err(Refusal::Unsupported(format!(
            "This project has no address on the native engine yet: {}.",
            reasons.join("; and ")
        ))));
    }
    let Https::Port(port) = https else {
        return None;
    };
    let intent = route_intent(&plan, Some(&routing)).ok()??;
    if !matches!(target, "" | "www") && target != name {
        return Some(Err(Refusal::Unsupported(BAD_TARGET.into())));
    }
    let dev = routing.project_origin.strip_prefix("https://")?;
    let origin = match preference {
        "dev" => &routing.project_origin,
        "alias" => match &routing.derived_oauth_alias {
            Some(alias) => alias,
            None => {
                return Some(Err(Refusal::Usage(
                    "This project has no OAuth alias address. Use --prefer dev or leave --prefer out.",
                )));
            }
        },
        _ => &routing.open_origin,
    };
    let host = origin.strip_prefix("https://")?;
    if !intent.routing.hostnames.iter().any(|h| h == host) {
        return None;
    }
    let url = if port == 443 {
        origin.clone()
    } else {
        format!("{origin}:{port}")
    };
    Some(Ok(Endpoint {
        root,
        dev: dev.into(),
        target: intent.routing.port,
        service: intent.service,
        url,
    }))
}
