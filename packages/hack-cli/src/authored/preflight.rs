//! Form and platform errors precede runtime and installation discovery.
//! Reading an empty Compose store is also conclusive, but only for the
//! selected checkout, before adoption or a linked owner can redirect it.
mod empty;
use super::*;
use crate::{activity::Lifecycle, inputs, launcher};
use std::sync::atomic::AtomicUsize;

const UNSUPPORTED: &str = "E_NATIVE_PROJECT_UNSUPPORTED";
const TARGETED: &str = "hack restart <service> restarts one service, which a native-format project does not support yet. Run hack restart to restart the whole project.";
enum Decision {
    Unsupported(String),
    Platform(String),
    Usage(String),
    Legacy,
    Saved(Box<empty::Answer>),
    Prerequisite(config::legacy::Issue),
    Confirm,
}

impl Decision {
    fn error_code(&self) -> Option<&'static str> {
        Some(match self {
            Self::Unsupported(_) | Self::Legacy => UNSUPPORTED,
            Self::Platform(_) => "E_UNSUPPORTED_PLATFORM",
            Self::Usage(_) => "E_USAGE",
            Self::Prerequisite(issue) => issue.code,
            Self::Saved(answer) => return answer.code(),
            Self::Confirm => "E_INTERACTIVE_REQUIRED",
        })
    }
    fn show(
        &self,
        cmd: &Invocation,
        project: &Project,
        file: &Authored,
        signal: &AtomicUsize,
    ) -> io::Result<ExitCode> {
        let json = cmd.flag("json");
        match self {
            Self::Legacy => inputs::legacy_only(json),
            Self::Prerequisite(issue) => output::failure(json, issue.code, &issue.message),
            Self::Usage(message) => output::usage(json, &cmd.path, message),
            Self::Saved(answer) => answer.show(cmd, project, file, signal),
            Self::Confirm => output::failure(
                json,
                "E_INTERACTIVE_REQUIRED",
                "Removing project data requires confirmation. Re-run with --remove-data --yes to confirm non-interactively.",
            ),
            Self::Platform(message) | Self::Unsupported(message) => {
                output::failure(json, self.error_code().expect("refusal code"), message)
            }
        }
    }
}

fn accepted(cmd: &Invocation) -> bool {
    let mut flags = vec![
        "no-interactive",
        "json",
        "path",
        "project",
        "branch",
        "profile",
        "env",
    ];
    let extra: &[&str] = match cmd.path.as_str() {
        "up" => &[
            "@services",
            "detach",
            "always",
            "use",
            "target",
            "wait",
            "offline",
            "refresh-images",
        ],
        "restart" => &["@services", "target", "wait"],
        "down" => &[
            "recover",
            "service",
            "target",
            "timeout",
            "prune-caches",
            "remove-data",
            "yes",
        ],
        "logs" => &[
            "@service",
            "follow",
            "no-follow",
            "tail",
            "pretty",
            "timestamps",
            "compose",
            "loki",
            "query",
            "services",
            "max-line-bytes",
            "since",
            "until",
        ],
        "exec" | "run" => &["@service", "@cmd", "workdir"],
        "ps" => &["wide"],
        "pull" => &[],
        _ => return false,
    };
    flags.extend_from_slice(extra);
    cmd.only(&flags)
}

fn options(cmd: &Invocation, names: &[&str]) -> Option<(String, bool)> {
    let given: Vec<_> = names
        .iter()
        .filter(|name| cmd.flag(name) || cmd.value(name).is_some())
        .map(|name| format!("--{name}"))
        .collect();
    let (last, rest) = given.split_last()?;
    if rest.is_empty() {
        Some((last.clone(), true))
    } else {
        Some((format!("{} and {last}", rest.join(", ")), false))
    }
}

fn compose_options(cmd: &Invocation) -> Option<Decision> {
    let op = cmd.path.as_str();
    let names: &[&str] = match op {
        "up" | "restart" => &["target"],
        "down" if cmd.flag("remove-data") && cmd.flag("recover") => return Some(Decision::Usage("hack down: --recover keeps the project's data; it cannot be combined with --remove-data.".into())),
        "down" if cmd.flag("remove-data") => &["target","timeout","prune-caches"],
        "down" => &["target", "timeout", "prune-caches", "yes"],
        "logs" if cmd.flag("timestamps") => {
            return Some(Decision::Usage(
                "--timestamps currently requires native --follow.".into(),
            ));
        }
        "logs" => &[
            "loki",
            "query",
            "services",
            "max-line-bytes",
            "since",
            "until",
        ],
        _ => &[],
    };
    if let Some((flags, single)) = options(cmd, names) {
        let verb = if single { "is" } else { "are" };
        return Some(Decision::Usage(format!(
            "hack {op}: {flags} {verb} not supported for a native-format project on the Compose backend yet."
        )));
    }
    if op == "logs" && cmd.flag("pretty") && !cmd.flag("json") {
        return Some(Decision::Usage("hack logs: --pretty is not supported for a native-format project on the Compose backend yet. Run hack logs for plain lines or hack logs --json for records.".into()));
    }
    if !matches!(op, "up" | "restart" | "run")
        && let Some((flags, single)) = options(cmd, &["env", "profile"])
    {
        let (verb, pronoun) = if single {
            ("is", "it")
        } else {
            ("are", "them")
        };
        return Some(Decision::Usage(format!(
            "hack {op}: {flags} {verb} set when the project starts. Run hack up or hack restart with {pronoun}; hack {op} uses the selection the project started with."
        )));
    }
    None
}

pub(crate) fn down_options(remove: bool) -> &'static str {
    if remove {
        "Native down --remove-data does not support --env, --profile, --target, --timeout or --prune-caches."
    } else {
        "Native down preserves data and does not support --env, --profile, --target, --timeout, --prune-caches or --yes (--yes confirms --remove-data)."
    }
}

pub(crate) fn log_usage(cmd: &Invocation) -> Option<String> {
    for name in [
        "profile",
        "compose",
        "loki",
        "services",
        "max-line-bytes",
        "query",
        "until",
        "pretty",
    ] {
        if cmd.flag(name) || cmd.value(name).is_some() {
            return Some(format!("Native logs do not support --{name}."));
        }
    }
    if cmd.flag("follow") && cmd.flag("no-follow") {
        return Some("Cannot combine --follow and --no-follow.".into());
    }
    let follow = cmd.follows_logs();
    // An absolute date or a duration contains digits. Leave other
    // plausible date formats to the original date parser.
    if follow
        && cmd.value("@service").is_some_and(native::service_name)
        && cmd.native_tail(true).is_some()
        && cmd.value("since").is_some_and(|raw| {
            !settings::trim(raw).eq_ignore_ascii_case("now")
                && !raw.bytes().any(|b| b.is_ascii_digit())
        })
    {
        return Some("Native --since requires a timestamp or duration.".into());
    }
    if !follow {
        if cmd.flag("timestamps") {
            return Some("Native --timestamps currently requires --follow.".into());
        }
        if cmd.value("since").is_some() {
            return Some("Native --since currently requires --follow.".into());
        }
    }
    None
}

fn native_form(cmd: &Invocation) -> Option<String> {
    let op = cmd.path.as_str();
    let flags: &[&str] = match op {
        "ps" => &["profile"],
        "exec" | "run" => &["json", "profile", "env"],
        "logs" => &[],
        _ => return None,
    };
    if let Some((flags, one)) = options(cmd, flags) {
        let verb = if one { "is" } else { "are" };
        return Some(format!(
            "{flags} {verb} not supported for a native-format project on the native engine yet"
        ));
    }
    match op {
        "logs" if cmd.value("@service").is_none() => {
            Some("it needs one service, as in hack logs <service>".into())
        }
        "logs" if !native::service_name(cmd.value("@service")?) || cmd.native_tail(cmd.follows_logs()).is_none() =>
            Some("the service name is not valid, or --tail is outside 1 to 1000 (0 to 1000 with --follow)".into()),
        "exec" | "run" if native::Arguments::parse(cmd).is_none() => {
            Some(format!(
                "it needs one service and a command, as in hack {op} <service> -- <command>, and --workdir must be an absolute path"
            ))
        }
        _ => None,
    }
}

fn resolve(
    cmd: &Invocation,
    exe: &Path,
    project: &Project,
    signal: &AtomicUsize,
    engine: Engine,
    document: &Value,
) -> Option<Decision> {
    let op = cmd.path.as_str();
    let usage = |message: &str| Some(Decision::Usage(message.to_owned()));
    let targeted = cmd.values("@services").next().is_some();
    let service = op == "down" && cmd.value("service").is_some();
    if cmd
        .value("target")
        .is_some_and(|s| !matches!(s, "auto" | "local" | "remote"))
    {
        return usage("Invalid --target value. Expected one of: auto, local, remote.");
    }
    if cmd.flag("offline") && cmd.flag("refresh-images") {
        return usage("Use either --refresh-images or --offline.");
    }
    if op == "pull" || op == "up" && cmd.flag("always") {
        return Some(Decision::Legacy);
    }
    if op == "restart" && targeted {
        return Some(Decision::Unsupported(TARGETED.into()));
    }
    if service
        && (cmd.flag("remove-data")
            || cmd.flag("recover")
            || cmd.flag("yes")
            || cmd.flag("prune-caches"))
    {
        return usage("down --service only stops a service on the local Compose backend.");
    }
    if engine == Engine::Compose {
        if cmd.flag("offline") || cmd.flag("refresh-images") {
            return usage("--refresh-images and --offline require the native backend.");
        }
        if service {
            return Some(Decision::Legacy);
        }
        if let Some(reason) = compose_options(cmd) {
            return Some(reason);
        }
        if let Some(message) = crate::compose::wait_refusal(cmd) {
            return usage(message);
        }
        if op == "up" && targeted {
            return usage(
                "hack up <service> acts on one service, which a native-format project does not support yet. Run hack up for the whole project.",
            );
        }
        if op == "run"
            && let Some(message) = native::direct::empty_selection(cmd)
        {
            return Some(Decision::Prerequisite(config::legacy::Issue {
                code: "E_USAGE",
                message: message.into(),
            }));
        }
        if matches!(op, "up" | "restart" | "run") {
            // Authored settings share these prerequisite declarations. They have
            // no selectable remote bindings, so no host check or login is run.
            let mut settings = serde_json::Map::new();
            for key in ["min_cli_version", "tools", "requires"] {
                if let Some(value) = document.get(key) {
                    settings.insert(key.into(), value.clone());
                }
            }
            if let Err(issue) = config::legacy::prerequisites::validate(&Value::Object(settings)) {
                return Some(Decision::Prerequisite(issue));
            }
        }
        return empty::check(cmd, exe, project, signal);
    }
    if op == "up" || service {
        return native::platform_refusal().map(Decision::Platform);
    }
    if op == "logs"
        && let Some(message) = log_usage(cmd)
    {
        return Some(Decision::Usage(message));
    }
    if op == "down" && cmd.value("timeout").is_some() {
        return usage(down_options(cmd.flag("remove-data")));
    }
    if cfg!(target_os = "macos") {
        if let Some(message) = native::direct::empty_selection(cmd) {
            return Some(Decision::Prerequisite(config::legacy::Issue {
                code: "E_USAGE",
                message: message.into(),
            }));
        }
        let reason = native_form(cmd)?;
        return Some(Decision::Unsupported(format!(
            "hack {op}: {reason}. This request ran no input or runtime operation."
        )));
    }
    let op = if op == "down" && cmd.flag("recover") {
        "down --recover"
    } else {
        op
    };
    Some(Decision::Unsupported(format!(
        "hack {op}: a native-format project runs on the native engine on macOS only. This request ran no input or runtime operation."
    )))
}

pub(super) fn lookup(
    cmd: &Invocation,
    problem: crate::project::Lookup,
) -> Option<io::Result<ExitCode>> {
    use crate::project::{Lookup, selector};
    if !accepted(cmd) || settings::var("HACK_AUTOSTART_LOGIN")? == "1" {
        return None;
    }
    let backend = settings::var("HACK_RUNTIME_BACKEND")?;
    if !matches!(backend.as_str(), "" | "native" | "compose") {
        return None;
    }
    let json = cmd.flag("json");
    let err = |code: &'static str, message: &str| {
        if json && cmd.follows_logs() && backend == "native" {
            output::stream_error(code, message)
        } else if code == "E_UNEXPECTED" {
            output::closed(json, message)
        } else if code == "E_USAGE" {
            output::usage(json, &cmd.path, message)
        } else {
            output::failure(json, code, message)
        }
    };
    let raw = settings::trim(cmd.value("project")?);
    let name = selector(raw).ok()?;
    if cmd.path == "up"
        && !cmd.flag("always")
        && backend == "native"
        && !cmd.flag("offline")
        && !cmd.flag("refresh-images")
        && cmd.value("target").is_none()
        && let Some(message) = native::platform_refusal()
    {
        return Some(err("E_UNSUPPORTED_PLATFORM", &message));
    }
    if cmd.path == "logs"
        && backend == "native"
        && let Some(message) = log_usage(cmd)
    {
        return Some(err("E_USAGE", &message));
    }
    if cmd.path == "up" && !json && problem == Lookup::Missing {
        let message = if cmd.flag("always") {
            format!(
                "selected project not registered ({})",
                crate::project::unknown_project(raw)?
            )
        } else if raw == name {
            format!("selected project not registered · use a registered project name (\"{name}\")")
        } else {
            crate::project::unknown_project(raw)?
        };
        let mark = if io::stderr().is_terminal() && settings::color_allowed()? {
            "\x1b[33m!\x1b[0m"
        } else {
            "!"
        };
        output::diagnostic(&format!("{mark} project  {message}"));
        return Some(Ok(ExitCode::FAILURE));
    }
    if cmd.flag("always") && matches!(problem, Lookup::DuplicateId(_) | Lookup::DuplicateName) {
        return None;
    }
    Some(match problem {
        Lookup::Changed => intent::Failure::Changed.show(cmd),
        Lookup::Both => err("E_USAGE", "Use either --path or --project (not both)."),
        Lookup::Missing if cmd.path == "pull" || cmd.flag("always") => {
            let description = crate::project::unknown_project(raw)?;
            err("E_USAGE", &description)
        }
        Lookup::Missing => err(
            "E_PROJECT_NOT_FOUND",
            "The selected project is not registered.",
        ),
        Lookup::DuplicateName => err(
            "E_UNEXPECTED",
            &format!(
                "Ambiguous project name \"{name}\". Multiple registrations share this name or alias; use --path and inspect 'hack projects' before renaming or pruning an entry."
            ),
        ),
        Lookup::DuplicateId(id) => {
            if !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                || id.len() > 128
            {
                return None;
            }
            err(
                "E_UNEXPECTED",
                &format!(
                    "Ambiguous project ID \"{id}\". Multiple registrations share this ID; inspect 'hack projects' before updating or removing an entry."
                ),
            )
        }
    })
}

pub(super) fn check(
    cmd: &Invocation,
    exe: &Path,
    project: &Project,
) -> Option<io::Result<ExitCode>> {
    if !accepted(cmd) {
        return None;
    }
    let start = project.origin(cmd);
    Authored::selected_path(project, start)?;
    let file = Authored::from_root(&project.root)?;
    let doc = hack_config_compiler::read_document(file.text.as_bytes()).ok()?;
    let engine = config::selected_engine(Some((&doc, &project.root)))?;
    // Restart reports its authored service and platform refusals before
    // launching any runtime, including on a candidate or login re-exec.
    if !(cmd.path == "restart" && engine == Engine::Native)
        && (settings::var("HACK_AUTOSTART_LOGIN")? == "1"
            || engine == Engine::Native && !settings::var("HACK_NATIVE_BINARY")?.is_empty())
    {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let decision = resolve(cmd, exe, project, &signals.status, engine, &doc);
    if let Some(code) = interrupted_exit(&signals.status) {
        return Some(Ok(code));
    }
    let mut decision = decision?;
    if let Decision::Saved(answer) = &decision
        && (!project.unchanged()
            || !file.unchanged()
            || !answer.current(project, cmd, &signals.status))
    {
        return Some(empty::changed(cmd));
    }
    if !file.unchanged() || !project.unchanged() {
        return None;
    }
    // A followed Native log stream reserves stdout for actual records,
    // even if the request fails before establishing the session.
    if engine == Engine::Native
        && cmd.flag("json")
        && cmd.follows_logs()
        && let Decision::Unsupported(message)
        | Decision::Usage(message)
        | Decision::Platform(message) = &decision
        && let Some(code) = decision.error_code()
    {
        return Some(output::stream_error(code, message));
    }
    if cmd.path == "run" {
        crate::standard::notice();
    }
    if cmd.path == "run"
        && let Decision::Saved(answer) = &mut decision
        && let Some((start, snapshot)) = answer.start()
    {
        return Some(
            start
                .execute(cmd, snapshot, &signals.status, || {
                    project.unchanged() && file.unchanged()
                })
                .0,
        );
    }
    if !matches!(cmd.path.as_str(), "up" | "restart" | "down") {
        return Some(decision.show(cmd, project, &file, &signals.status));
    }
    let activity = if cmd.path == "restart" && engine == Engine::Native {
        Lifecycle::restart_refusal(cmd, project)?
    } else {
        Lifecycle::select(cmd, project)?
    };
    let eligible = !cmd
        .value("target")
        .is_some_and(|s| !matches!(s, "auto" | "local" | "remote"))
        && !(cmd.flag("offline") && cmd.flag("refresh-images"))
        && !(cmd.path == "down" && engine == Engine::Native && cmd.value("timeout").is_some());
    let prepared = intent::prepare(activity, cmd, project, &file, &signals.status, eligible)?;
    crate::standard::notice();
    let (activity, _) = match prepared {
        Ok(pair) => pair,
        Err(e) => return Some(e.show(cmd)),
    };
    if let Some(code) = interrupted_exit(&signals.status) {
        return Some(Ok(code));
    }
    // Publication may wait on the registry. Never claim a missing
    // generation if a concurrent up created the store while we waited.
    if engine == Engine::Compose
        && matches!(cmd.path.as_str(), "up" | "restart")
        && matches!(&decision, Decision::Saved(_))
    {
        if doc
            .get("localDirectories")
            .is_some_and(|v| v.as_array().is_none_or(|dirs| !dirs.is_empty()))
        {
            output::diagnostic(
                "localDirectories is not applied to authored or imported projects on the native backend; services keep those directories on the shared source.",
            );
        }
        for line in config::settings_notes(&doc, Engine::Compose, false) {
            output::diagnostic(&line);
        }
    }
    let (result, code) = if let Decision::Saved(answer) = &decision
        && (!project.unchanged()
            || !file.unchanged()
            || !answer.current(project, cmd, &signals.status))
    {
        (empty::changed(cmd), Some("E_LIFECYCLE_FAILED"))
    } else if let Decision::Saved(answer) = &mut decision
        && let Some((start, snapshot)) = answer.start()
    {
        start.execute(cmd, snapshot, &signals.status, || {
            project.unchanged() && activity.admitted()
        })
    } else if cmd.path == "down"
        && let Decision::Saved(answer) = &decision
        && let Some(snapshot) = answer.generation()
    {
        crate::compose::authored::down(cmd, project, snapshot, &signals.status, || {
            project.unchanged() && file.unchanged() && activity.admitted()
        })
    } else {
        (
            decision.show(cmd, project, &file, &signals.status),
            decision.error_code(),
        )
    };
    if engine == Engine::Compose {
        activity.finish_compose(&result, &cmd.path, code, None, vec![])
    } else if cmd.path == "down" {
        activity.finish_down(&result, code == Some("E_USAGE"))
    } else {
        activity.finish_up(&result, code, false, cmd.path == "restart")
    }
    Some(result)
}
