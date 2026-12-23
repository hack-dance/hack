//! A declined operation can still have a conclusive selection error. Only
//! answer after a read-only lookup. An inaccessible input, changed registration,
//! or ambiguous project must go back to the resolver with the original argv.
use super::{Invocation, Project, settings};
use crate::{
    authored, compose,
    config::{self, Engine, legacy},
    native, output,
};
use std::{
    io::{self, IsTerminal},
    path::Path,
    process::ExitCode,
};

const CODE: &str = "E_PROJECT_NOT_FOUND";
const MESSAGE: &str = "No .hack/ (or legacy .dev/) found. Run: hack init";
type Reply = io::Result<ExitCode>;

enum Problem {
    Absent,
    Both,
    Unknown(String),
}

fn lookup(cmd: &Invocation) -> Option<Problem> {
    let path = cmd.value("path").filter(|s| !s.is_empty());
    if let Some(name) = cmd.value("project") {
        if path.is_some() {
            return Some(Problem::Both);
        }
        let problem = Project::select(cmd).err()?;
        return super::unknown_selection(problem, name).map(Problem::Unknown);
    }
    let start = settings::absolute(Path::new(path.unwrap_or(".")))?;
    Project::select(cmd).err()?;
    matches!(legacy::discover(&start)?, legacy::Family::Absent).then_some(Problem::Absent)
}

fn start_error(path: Option<&str>) -> Option<Reply> {
    let mark = if io::stderr().is_terminal() && settings::color_allowed()? {
        "\x1b[33m!\x1b[0m"
    } else {
        "!"
    };
    let message = if let Some(path) = path {
        if path.chars().any(char::is_control) || path.len() > 512 {
            return None;
        }
        let selected = serde_json::to_string(path).ok()?;
        format!(
            "no project found at the selected path · use a configured project path ({selected})"
        )
    } else {
        format!(
            "{CODE}: {MESSAGE}\n  this start needs a configured project. run:\n  hack init --auto"
        )
    };
    output::diagnostic(&format!("{mark} project  {message}"));
    Some(Ok(ExitCode::FAILURE))
}

pub(crate) fn progress_usage(cmd: &Invocation) -> Option<&'static str> {
    if !cmd.flag("progress") || !matches!(cmd.path.as_str(), "up" | "down" | "restart") {
        return None;
    }
    let native = crate::standard::native_project().is_some()
        || match settings::var("HACK_RUNTIME_BACKEND")?.as_str() {
            "native" => true,
            "compose" => false,
            _ => {
                let project = Project::select_direct(cmd)?;
                let settings = compose::Compose::settings(&project, project.origin(cmd))?;
                config::selected_engine(Some((&settings, &project.root)))? == Engine::Native
            }
        };
    lifecycle_options(cmd, native)
}

pub(crate) fn lifecycle_options(cmd: &Invocation, native: bool) -> Option<&'static str> {
    let op = cmd.path.as_str();
    if !native && (cmd.flag("timings") || cmd.value("timings-file").is_some()) {
        return Some("--timings and --timings-file require the native backend.");
    }
    if op == "up" && native && cmd.value("host-ca-bundle").is_some() {
        return Some(
            "--host-ca-bundle requires the Compose backend (host_ca_bundle_native_unsupported).",
        );
    }
    if op == "restart" {
        let attempt = cmd.value("expect-finalization-attempt");
        let recover = cmd.flag("recover-frontend");
        let pid = cmd
            .value("expect-frontend-pid")
            .and_then(crate::cli::finite_number);
        if recover
            && attempt.is_none_or(|v| {
                v.len() != 32
                    || !v
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            })
            || recover
                && pid.is_some_and(|n| {
                    n.fract() != 0.0 || !(2.0..=9_007_199_254_740_991.0).contains(&n)
                })
            || !recover && (attempt.is_some() || pid.is_some())
        {
            return Some(
                "Native frontend recovery requires --recover-frontend and the exact --expect-finalization-attempt; legacy state also requires --expect-frontend-pid.",
            );
        }
    }
    let service = op == "down" && cmd.value("service").is_some();
    if matches!(op, "up" | "down" | "restart") {
        if let Some(name) = cmd.value("expect-compose-project")
            && (native || cmd.value("target") != Some("local") || !compose::valid_project(name))
        {
            return Some(
                "--expect-compose-project requires a nonempty name valid for Compose and --target local on Compose.",
            );
        }
        if cmd
            .value("target")
            .is_some_and(|v| !matches!(v, "auto" | "local" | "remote"))
        {
            return Some("Invalid --target value. Expected one of: auto, local, remote.");
        }
    }
    if !service && cmd.flag("progress") {
        if !cmd.flag("json") {
            return Some("--progress requires --json.");
        }
        if native {
            return Some("Native lifecycle commands do not support --progress yet.");
        }
    }
    if service
        && cmd
            .value("service")
            .is_some_and(|name| crate::settings::trim(name).is_empty())
    {
        return Some("--service requires a Compose service name.");
    }
    if service
        && (cmd.flag("progress")
            || cmd.flag("remove-data")
            || cmd.flag("recover")
            || cmd.flag("yes")
            || cmd.flag("prune-caches"))
    {
        return Some("down --service only stops a service on the local Compose backend.");
    }
    if cmd.flag("offline") && cmd.flag("refresh-images") {
        return Some("Use either --refresh-images or --offline.");
    }
    None
}

fn lifecycle_usage(cmd: &Invocation, native: bool) -> Option<&'static str> {
    let op = cmd.path.as_str();
    if let Some(message) = lifecycle_options(cmd, native) {
        return Some(message);
    }
    if native {
        if op == "exec" && cmd.value("expect-compose-project").is_some() {
            return Some("--expect-compose-project requires foreground Compose exec.");
        }
        return None;
    }
    if cmd.flag("offline") || cmd.flag("refresh-images") {
        return Some("--refresh-images and --offline require the native backend.");
    }
    if op == "down" && cmd.flag("recover") {
        return Some("--recover requires the native backend.");
    }
    if op == "logs" && cmd.flag("timestamps") {
        return Some("--timestamps currently requires native --follow.");
    }
    if !cmd.flag("always") {
        return compose::wait_refusal(cmd);
    }
    None
}

fn runtime_error(cmd: &Invocation, native: bool) -> Option<Reply> {
    let path = cmd.path.as_str();
    let machine = cmd.flag("json");
    let usage = |m: &str| output::usage(machine, path, m);
    if let Some(problem) = lifecycle_usage(cmd, native) {
        return Some(usage(problem));
    }
    if machine && path == "logs" && cmd.follows_logs() && native {
        if let Some(issue) = authored::log_usage(cmd) {
            return Some(output::stream_error("E_USAGE", &issue));
        }
        return Some(output::stream_error(CODE, MESSAGE));
    }
    if native {
        if path == "logs"
            && let Some(issue) = authored::log_usage(cmd)
        {
            return Some(usage(&issue));
        }
        if path == "use" {
            return Some(output::failure(
                machine,
                "E_NATIVE_PROJECT_UNSUPPORTED",
                "Remote selection currently requires the Compose backend.",
            ));
        }
        if path == "down" && cmd.value("timeout").is_some() {
            return Some(usage(authored::down_options(cmd.flag("remove-data"))));
        }
        if !cmd.flag("always")
            && (matches!(path, "up" | "down" | "restart" | "exec" | "run")
                || path == "logs" && cmd.value("expect-compose-project").is_some())
        {
            return Some(output::failure(
                machine,
                "E_UNSUPPORTED_PLATFORM",
                &native::platform_refusal()?,
            ));
        }
    }
    if !native
        && path == "down"
        && let Some(raw) = cmd.value("timeout")
        && let Err(problem) = compose::parse_stop_timeout(raw)
    {
        return Some(output::failure(machine, "E_USAGE", &problem));
    }
    if path == "up" && !machine {
        return start_error(cmd.value("path"));
    }
    Some(output::failure(machine, CODE, MESSAGE))
}

pub(crate) fn reply(cmd: &Invocation) -> Option<Reply> {
    let path = cmd.path.as_str();
    let runtime = matches!(
        path,
        "up" | "down" | "restart" | "ps" | "exec" | "run" | "logs" | "pull" | "open" | "use"
    );
    if !runtime
        && !matches!(
            path,
            "commands read"
                | "commands show"
                | "commands cancel"
                | "data export"
                | "branch add"
                | "branch list"
                | "branch remove"
                | "branch open"
                | "env list"
                | "env get"
                | "env explain"
                | "env protect"
                | "env fix-perms"
                | "env hydrate"
                | "env materialize"
                | "env add"
                | "env set"
                | "env unset"
                | "env overlay list"
                | "env overlay add"
                | "env exec"
                | "env shell"
                | "host exec"
                | "host shell"
                | "config get"
                | "config set"
        )
    {
        return None;
    }
    if cmd.flag("help")
        || cmd.flag("version")
        || !settings::valid_candidate()
        || (settings::pending_candidate() && !matches!(path, "config get" | "config set"))
        || (cmd.flag("global") && matches!(path, "config get" | "config set"))
        || settings::var("HACK_AUTOSTART_LOGIN")? == "1"
    {
        return None;
    }
    let problem = lookup(cmd)?;
    let json = cmd.flag("json");
    if let Some(message) = &cmd.selection.sensitive_error {
        output::diagnostic(message);
        return Some(Ok(ExitCode::FAILURE));
    }
    if cmd
        .value("lifetime")
        .is_some_and(|v| !matches!(v, "command" | "persistent"))
    {
        return Some(output::usage(
            json,
            path,
            "--lifetime must be command or persistent.",
        ));
    }
    match problem {
        Problem::Both => Some(output::usage(
            json,
            path,
            "Use either --path or --project (not both).",
        )),
        Problem::Unknown(_)
            if path == "open" || (matches!(path, "exec" | "run") && cmd.flag("detach")) =>
        {
            Some(output::failure(
                json,
                CODE,
                "The selected project is not registered.",
            ))
        }
        Problem::Unknown(message) if !runtime || path == "use" => {
            Some(output::usage(json, path, &message))
        }
        Problem::Unknown(_) => None,
        Problem::Absent if runtime => {
            let native = config::selected_engine(None)? == Engine::Native;
            if native && (cmd.flag("timings") || cmd.value("timings-file").is_some()) {
                return None;
            }
            runtime_error(cmd, native)
        }
        Problem::Absent => {
            if matches!(path, "env add" | "env set")
                && let Some(issue) = config::missing_environment_input(cmd)
            {
                return Some(issue);
            }
            Some(output::failure(json, CODE, MESSAGE))
        }
    }
}
