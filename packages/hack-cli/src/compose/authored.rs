//! Saved operations for authored projects running on Docker Compose.
//! Decide support before acquiring a lease. After that point neither an
//! interrupted observation nor a failed process can select another CLI.
mod endpoint;
mod engine;
pub(crate) mod hooks;
mod readiness;
mod routes;
mod start;
mod stop;
pub(crate) use start::{Issue as StartIssue, Start};
pub(crate) use stop::down;
mod inventory;
use super::{client::Client, foreground, log_snapshot, retained_table};
use crate::{
    cli::{Invocation, finite_number},
    output,
    process::{Inherited, interrupted_exit},
    project::Project,
    saved::compose::{self, Generation, Snapshot, State},
    settings,
    terminal::Restore,
};
use engine::Engine;
pub(super) use inventory::Formats;
pub(super) use routes::Formats as RouteFormats;
use serde_json::json;
use std::{
    collections::BTreeMap,
    io::{self, IsTerminal},
    process::{Command, ExitCode},
    sync::atomic::AtomicUsize,
};

/// Engine selection and the selected operation must decode the same receipt.
/// Service reads and a stop that keeps data can use volume metadata. Never use
/// that evidence to start a workload, run code, remove data or recover a witness.
pub(crate) fn inspect(
    project: &Project,
    cmd: &Invocation,
    signal: &AtomicUsize,
) -> Option<Snapshot> {
    if matches!(cmd.path.as_str(), "ps" | "logs") || cmd.path == "down" && !cmd.flag("remove-data")
    {
        let observed = compose::observe_services(
            &project.root,
            cmd.value("branch"),
            signal,
            cmd.path == "ps",
        )?;
        if cmd.path == "down"
            && let State::Generation(g) = &observed.state
            && g.volumes.pending
            && cmd.flag("recover")
        {
            return None;
        }
        Some(observed)
    } else {
        compose::observe(&project.root, cmd.value("branch"), signal)
    }
}

type Result<T> = std::result::Result<T, Error>;
enum Error {
    Hook(hooks::Failure),
    Render(start::render::Refusal),
    Inputs(&'static str, &'static str),
    Diagnostics(String, serde_json::Value),
    Source(String),
    HookPending,
    HookInputs,
    StopWithHook,
    StopRouting,
    DifferentInputs,
    NetworkTransition,
    CustomNetwork,
    Routing,
    RoutedReady,
    Replaced,
    StartUncertain(&'static str, &'static str),
    Startup,
    Uncertain,
    Incomplete,
    Prior(String),
    EffectOwnership,
    EffectStorage,
    Unverified,
    Timeout,
    Changed,
    Disagreement,
    Ownership,
    State,
    Probe,
    ProbeTimeout,
    ReadTimeout(Option<Box<readiness::Timeout>>),
    Budget,
    Service,
}

impl Error {
    fn effect(self) -> Self {
        match self {
            Self::Ownership => Self::EffectOwnership,
            other => other,
        }
    }
    fn diagnostics(&self) -> (&'static str, &'static str, Option<&'static str>) {
        match self {
            Self::Hook(failure) => failure.reason(),
            Self::HookInputs => (
                "E_CONFIG_INVALID",
                "Native down-hook inputs differ from the saved generation; stop remains incomplete. Use explicit down --recover to stop saved resources without replaying hooks. Values omitted.",
                None,
            ),
            Self::Inputs(code, message) => (code, message, None),
            Self::Source(_) => (
                "E_ENV_SOURCE_UNAVAILABLE",
                "A managed source is unavailable.",
                None,
            ),
            Self::Diagnostics(..) => (
                "E_CONFIG_INVALID",
                "Native execution inputs are invalid.",
                None,
            ),
            Self::Render(_) => (
                "E_NATIVE_PROJECT_UNSUPPORTED",
                "Unsupported native Compose workload.",
                None,
            ),
            Self::HookPending => ("E_LIFECYCLE_FAILED", hooks::PENDING, None),
            Self::StopRouting => (
                "E_CONFIG_INVALID",
                "Owned native Compose containers stopped; routing claims and the recovery generation remain retained because prior route effects or the exact ingress could not be verified. Retry down --recover after restoring the verified ingress. Values omitted.",
                None,
            ),
            Self::StopWithHook => (
                "E_LIFECYCLE_FAILED",
                "Owned native Compose containers stopped; host hook completion remains uncertain and recovery is not supported in this slice. Persistent data, routing claims and the recovery generation are retained. Values omitted.",
                None,
            ),
            Self::Startup => (
                "E_STARTUP_INCOMPLETE",
                "Native Compose execution is incomplete; inspect saved state and use explicit owned stop recovery before retrying.",
                None,
            ),
            Self::Uncertain | Self::EffectStorage | Self::StartUncertain(..) => (
                "E_CONFIG_INVALID",
                "Native Compose operation has an uncertain outcome; inspect the saved generation or explicitly stop its owned resources before retrying.",
                None,
            ),
            Self::Incomplete => (
                "E_COMPOSE_FAILED",
                "Native Compose stop is incomplete; saved ownership and persistent data are retained.",
                None,
            ),
            Self::Prior(_) => (
                "E_RECOVERY_REQUIRED",
                "A Compose operation is pending. Select the original Docker engine. For the same project and branch, check hack ps --json and use hack down --recover to stop the pending operation.",
                None,
            ),
            Self::EffectOwnership => (
                "E_CONFIG_INVALID",
                "Native Compose state is unsafe or changed; values omitted. Inspect owned state before recovery.",
                None,
            ),

            Self::Unverified => (
                "E_COMPOSE_FAILED",
                "Could not verify the Docker daemon. Check Docker with the original client settings before retrying.",
                Some("compose_engine_unverified"),
            ),
            Self::Timeout => (
                "E_COMPOSE_FAILED",
                "The time available to verify the Docker daemon ran out. Check the project with hack ps --json on the original daemon before retrying.",
                Some("compose_engine_timeout"),
            ),
            Self::Changed => (
                "E_RECOVERY_REQUIRED",
                "The Docker daemon or client selection changed. Restore the original Docker settings and daemon, then check this project with hack ps --json.",
                Some("compose_engine_changed"),
            ),
            Self::Disagreement => (
                "E_RECOVERY_REQUIRED",
                "The Docker CLI and socket report different daemons. Check the Docker context and socket. For a saved project, restore its original daemon and run hack ps --json.",
                Some("compose_engine_changed"),
            ),
            Self::State => (
                "E_CONFIG_INVALID",
                "Native Compose state is unsafe or changed; values omitted. Inspect owned state before recovery.",
                None,
            ),
            Self::Ownership => (
                "E_CONFIG_INVALID",
                "Native Compose resource ownership is missing, conflicting or changed; values omitted.",
                None,
            ),
            Self::Probe => (
                "E_CONFIG_INVALID",
                "Native Compose ownership could not be inspected; values omitted.",
                None,
            ),
            Self::ReadTimeout(_) => (
                "E_RECOVERY_REQUIRED",
                "Docker readiness inspection timed out. Check hack ps --json. Use hack down --recover to stop owned resources before retrying.",
                None,
            ),
            Self::ProbeTimeout => (
                "E_COMPOSE_FAILED",
                "Native Compose ownership inspection timed out; values omitted.",
                None,
            ),
            Self::Budget => (
                "E_CONFIG_INVALID",
                "Native Compose ownership inspection exceeded its I/O budget; values omitted.",
                None,
            ),
            Self::Routing => (
                "E_NATIVE_COMPOSE_ROUTING",
                "Native Compose routing is unsupported or inconsistent; values omitted.",
                None,
            ),
            Self::RoutedReady => (
                "E_STARTUP_INCOMPLETE",
                "The routed native instance or run dependencies are not ready; values omitted.",
                None,
            ),
            Self::Replaced => (
                "E_STARTUP_INCOMPLETE",
                "Retained native containers changed during the one-off command; values omitted.",
                None,
            ),
            Self::CustomNetwork => (
                "E_NATIVE_PROJECT_UNSUPPORTED",
                "Native Compose run with custom networks requires qualified one-off attachment behavior. Use up or restart for this project; no engine operation ran. Values omitted.",
                None,
            ),
            Self::NetworkTransition => (
                "E_CONFIG_INVALID",
                "Native Compose network topology changed. Run hack down for this instance before applying the change; values omitted.",
                None,
            ),
            Self::DifferentInputs => (
                "E_CONFIG_INVALID",
                "Native Compose inputs differ from the saved run generation. Run up or restart first; values omitted.",
                None,
            ),
            Self::Service => (
                "E_SERVICE_NOT_FOUND",
                "The selected workload is not in the saved native Compose generation.",
                None,
            ),
        }
    }
    fn show(&self, cmd: &Invocation, signal: &AtomicUsize) -> io::Result<ExitCode> {
        if let Self::Source(message) = self {
            return output::failure(cmd.flag("json"), "E_ENV_SOURCE_UNAVAILABLE", message);
        }
        if let Self::Diagnostics(message, detail) = self {
            return output::with_detail(
                cmd.flag("json"),
                "E_CONFIG_INVALID",
                message,
                detail.clone(),
            );
        }
        if let Self::Render(issue) = self {
            let (message, detail) = issue.describe();
            return output::with_detail(
                cmd.flag("json"),
                "E_NATIVE_PROJECT_UNSUPPORTED",
                &message,
                detail,
            );
        }
        if let Self::Hook(failure) = self {
            return failure.show(cmd);
        }
        let (code, mut message, reason) = self.diagnostics();
        let amended;
        if cmd.flag("remove-data") {
            amended = format!(
                "{message} --remove-data removed nothing: data is removed only after a confirmed stop."
            );
            message = &amended;
        }
        if let Self::ReadTimeout(timeout) = self {
            let mut refusal = timeout
                .as_ref()
                .map_or_else(|| json!({}), |facts| json!(facts));
            refusal["stage"] = json!("compose-readiness");
            refusal["reason"] = json!("probe-timeout");
            if !cmd.flag("json") {
                readiness::diagnostic(
                    io::stderr(),
                    signal,
                    format!("ERROR: {code}: {message} {refusal}\n").into_bytes(),
                );
                return Ok(ExitCode::FAILURE);
            }
            return output::with_detail(
                true,
                code,
                message,
                json!({"native_compose_effect_refusal":refusal}),
            );
        }
        let boundary = match self {
            Self::StartUncertain(stage, reason) => Some((*stage, *reason)),
            Self::EffectOwnership => Some(("effect-ownership", "resource-ownership")),
            Self::EffectStorage => Some(("effect-storage-observation", "private-state")),
            Self::Uncertain => Some(("effect-admission", "private-uncertain")),
            _ => None,
        };
        if let Some((stage, reason)) = boundary {
            if !cmd.flag("json") {
                output::diagnostic(&format!(
                    "ERROR: {code}: {message}\nERROR: Refusal boundary: {stage} ({reason}); values omitted."
                ));
                return Ok(ExitCode::FAILURE);
            }
            return output::with_detail(
                true,
                code,
                message,
                json!({"native_compose_effect_refusal":{"stage":stage,"reason":reason}}),
            );
        }
        if let Self::Prior(op) = self {
            return output::with_detail(
                cmd.flag("json"),
                code,
                message,
                json!({"reason":"pending_operation","operation":op}),
            );
        }
        if let Some(reason) = reason {
            return output::with_detail(cmd.flag("json"), code, message, json!({"reason":reason}));
        }
        output::failure(cmd.flag("json"), code, message)
    }
}

pub(crate) fn accepts(cmd: &Invocation) -> Option<()> {
    match cmd.path.as_str() {
        "ps" => Some(()),
        "down" => {
            if cmd.flag("remove-data") && !cmd.flag("yes") {
                return None;
            }
            stop::timeout()?;
            Some(())
        }
        "exec" => {
            cmd.value("@service")?;
            (!cmd.flag("json") && !cmd.values("@cmd").next()?.is_empty()).then_some(())
        }
        "logs" => {
            if cmd.flag("follow") && cmd.flag("no-follow") {
                return None;
            }
            if let Some(tail) = cmd.value("tail") {
                finite_number(tail)?;
            }
            Some(())
        }
        _ => None,
    }
}

pub(crate) fn run(
    cmd: &Invocation,
    g: &Generation,
    signal: &AtomicUsize,
    current: impl Fn() -> bool,
) -> io::Result<ExitCode> {
    let result = g
        .leased(|file| {
            let check = || {
                if current() && file.unchanged().is_some() && interrupted_exit(signal).is_none() {
                    Ok(())
                } else {
                    Err(Error::State)
                }
            };
            check()?;
            let client = Client {
                cwd: &g.root,
                globals: &BTreeMap::new(),
                signal,
            };
            let mut engine = Engine::bind(&client, g)?;
            check()?;
            let purpose = if cmd.path == "exec" {
                inventory::Purpose::Strict
            } else {
                inventory::Purpose::Read
            };
            let rows = inventory::read(
                &engine,
                purpose,
                std::time::Instant::now() + std::time::Duration::from_secs(15),
            )?;
            check()?;
            engine.confirm()?;
            check()?;
            engine.check()?;
            if cmd.path == "ps" {
                return Ok(status(cmd, g, &rows.containers));
            }
            if cmd
                .value("@service")
                .is_some_and(|service| !g.workloads.contains_key(service))
            {
                return Err(Error::Service);
            }
            let mut process = compose(&engine, cmd)?;
            check()?;
            engine.check()?;
            Ok(if cmd.path == "exec" {
                execute(&mut process, signal)
            } else {
                log_snapshot::saved(&mut process, cmd, &g.name, signal)
            })
        })
        .unwrap_or(Err(Error::State));
    if let Some(code) = interrupted_exit(signal) {
        return Ok(code);
    }
    result.unwrap_or_else(|error| error.show(cmd, signal))
}

fn status(cmd: &Invocation, g: &Generation, rows: &[inventory::Container]) -> io::Result<ExitCode> {
    if g.hook.is_some() && !cmd.flag("json") {
        output::diagnostic(
            "Native host hook completion remains uncertain; hook recovery is not supported in this slice.",
        );
    }
    if g.volumes.pending && !cmd.flag("json") {
        output::diagnostic(
            "Native storage continuity or helper completion remains uncertain; saved recovery retains its anchors. Values omitted.",
        );
    }
    if cmd.flag("json") {
        output::result(
            json!({"composeProject":g.name,"stopped":g.stopped,"pending":g.pending.is_some() || g.volumes.pending,
            "beforeHooksPending":g.hook.is_some(),"hostHookPhase":g.hook,"services":rows}),
        )?;
    } else if rows.is_empty() {
        let mut head = vec!["SERVICE".into(), "ADDRESS".into(), "STATE".into()];
        if cmd.flag("wide") {
            head.extend(["CONTAINER".into(), "EXIT CODE".into(), "PORTS".into()]);
        }
        output::table(&[head], "0 services")?;
    } else {
        retained_table(
            &mut io::stdout().lock(),
            cmd.flag("wide"),
            settings::color().unwrap_or(false),
            g.ingress.as_ref().map(|r| &r.addresses),
            rows.iter().map(|row| {
                let state = if row.status == "running" {
                    row.health.as_deref().unwrap_or(&row.status)
                } else {
                    &row.status
                };
                (
                    row.service.as_str(),
                    state,
                    row.name.as_str(),
                    (row.status == "exited").then_some(row.exit_code),
                )
            }),
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

fn compose(engine: &Engine, cmd: &Invocation) -> Result<Command> {
    compose_command(engine, cmd, None)
}
fn compose_command(engine: &Engine, cmd: &Invocation, oneoff: Option<&str>) -> Result<Command> {
    let g = engine.generation;
    let mut child = engine.client.helper(&["compose", "-p", &g.name, "-f"]);
    let directory = match &g.projection_id {
        Some(id) if cmd.path == "run" => g.directory.join("oneoffs").join(id),
        Some(_) => return Err(Error::State),
        None => g.directory.clone(),
    };
    child
        .arg(directory.join("compose.json"))
        .env("COMPOSE_DISABLE_ENV_FILE", "1")
        .env("COMPOSE_ENV_FILES", "")
        .env("COMPOSE_PROFILES", g.profiles.join(","))
        .env("COMPOSE_REMOVE_ORPHANS", "0");
    for profile in &g.profiles {
        child.args(["--profile", profile]);
    }
    if matches!(cmd.path.as_str(), "up" | "restart") {
        child.arg("up");
        if g.has_builds {
            child.arg("--no-build");
        }
        child.args(["-d", "--remove-orphans"]);
        if cmd.path == "restart" {
            child.arg("--force-recreate");
        }
    } else if cmd.path == "run" {
        child.arg("run");
        if g.projection_id.is_some() {
            child.arg("--no-deps");
        }
        child.args(["--name", oneoff.ok_or(Error::State)?]);
        foreground::arguments(
            &mut child,
            cmd,
            cmd.value("@service").ok_or(Error::Service)?,
        );
    } else if cmd.path == "down" {
        child.args(["down", "--remove-orphans"]);
    } else if cmd.path == "exec" {
        child.arg("exec");
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            child.arg("-T");
        }
        foreground::arguments(
            &mut child,
            cmd,
            cmd.value("@service").ok_or(Error::Service)?,
        );
    } else {
        child.arg("logs");
        if cmd.follows_logs() {
            child.arg("--follow");
        }
        let count = cmd.value("tail").and_then(finite_number).unwrap_or(200.);
        child.args([
            "--tail",
            ryu_js::Buffer::new().format(count),
            "--timestamps",
            "--no-color",
        ]);
        child.args(cmd.value("@service"));
    }
    engine.isolate(&child)
}

fn execute(child: &mut Command, signal: &AtomicUsize) -> io::Result<ExitCode> {
    let events = Inherited::listen()?;
    let _terminal = Restore::stdin()?;
    if let Some(code) = interrupted_exit(signal) {
        return Ok(code);
    }
    let code = events.wait(child.spawn()?)?;
    Ok(ExitCode::from(code))
}
