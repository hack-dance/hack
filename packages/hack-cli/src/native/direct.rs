//! Native project VM commands. Only discovery may decline a request. Once a
//! selected project is contacted, an uncertain reply must never replay it.
#[cfg(direct_authored)]
mod authored;
mod definition;
mod directories;
mod environment;
mod exec;
pub(crate) use exec::empty_selection;
pub(crate) mod host;
mod input;
mod intent;
pub(crate) use input::inventory_dotenv;
mod lifecycle;
pub(crate) mod listing;
mod logs;
mod options;
pub(crate) mod owner;
mod prepare;
mod pull;
mod review;
mod state;
mod status;
mod submit;
#[cfg(test)]
mod tests;

use super::{RuntimeFile, bundled, runtime_command, selected_home, standard_transport};
use crate::{
    cli::Invocation,
    compose::{Compose, Instance},
    config::{self, Engine},
    output,
    process::{QuitSignals, Task, interrupted_exit},
    project::Project,
    saved::direct::{Phase, Run, Store},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{io, path::Path, process::ExitCode, sync::atomic::AtomicUsize, time::Duration};

const DOWN_TIMEOUT_MS: u64 = 45_000;

const REFUSED: &str = "The direct VM did not confirm the selected project or boot. Check hack ps and the original native home before retrying.";

/// The runtime reports the step, not the cause, so suggest and never assert one.
const UNCONFIRMED: &str = "The direct VM did not confirm that a service started, so Hack stopped the VM. Hack cannot tell why. One possible cause is a missing working directory or one the service user cannot enter. Check the command, user and the image's default directory. If needed, set working_dir in Compose or working_directory in the native project file. Check hack ps and the original native home before running hack up again.";

#[derive(Serialize)]
struct Scope<'a> {
    project: &'a Path,
    namespace: &'a str,
    branch: Option<&'a str>,
    owner: &'a str,
    run: &'a str,
}

#[derive(Serialize, Default)]
struct Details<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    service: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tail: Option<u16>,
}

#[derive(Serialize)]
struct Request<'a, D> {
    scope: Scope<'a>,
    boot: Option<&'a str>,
    timeout_ms: u64,
    #[serde(flatten)]
    details: D,
}

struct Call<'a, D> {
    action: &'a str,
    details: D,
    flags: &'a [String],
    timeout_ms: u64,
    /// The project lock that this request works under.
    held: Option<&'a crate::saved::direct::Operation>,
}

struct Client<'a> {
    project: &'a Project,
    branch: Option<&'a str>,
    home: &'a Path,
    binary: &'a Path,
    pin: RuntimeFile,
    signal: &'a AtomicUsize,
    validate: &'a dyn Fn() -> Option<()>,
    // Cleanup may outlive a hook's edits to the launch settings. Runtime
    // and checkout identity must still hold, along with the stored owner,
    // boot, operation lock and attempt token.
    authority: &'a dyn Fn() -> Option<()>,
}

impl Client<'_> {
    fn candidate(&self) -> Option<hack_runtime_core::Candidate> {
        self.pin.check(self.binary)?;
        let mut candidate = hack_runtime_core::Candidate::discover_installed(self.home).ok()?;
        candidate.executable = self.binary.into();
        Some(candidate)
    }
    fn check(&self, store: &Store) -> Option<()> {
        if interrupted_exit(self.signal).is_some() {
            return None;
        }
        (self.validate)()?;
        #[cfg(direct_authored)]
        if store.authored()
            != crate::inputs::Authored::selected_path(self.project, &self.project.root).is_some()
        {
            return None;
        }
        self.pin.check(self.binary)?;
        store.check()
    }

    fn request<T: DeserializeOwned>(
        &self,
        store: &Store,
        run: &Run,
        action: &str,
        details: Details<'_>,
    ) -> Option<T> {
        self.request_checked(store, run, action, details, None, || Some(()))
    }
    fn request_checked<T: DeserializeOwned>(
        &self,
        store: &Store,
        run: &Run,
        action: &str,
        details: impl Serialize,
        held: Option<&crate::saved::direct::Operation>,
        confirm: impl FnOnce() -> Option<()>,
    ) -> Option<T> {
        self.send(
            store,
            run,
            Call {
                action,
                details,
                flags: &[],
                timeout_ms: if action == "down" {
                    DOWN_TIMEOUT_MS
                } else {
                    30_000
                },
                held,
            },
            confirm,
        )
    }

    fn send<T: DeserializeOwned>(
        &self,
        store: &Store,
        run: &Run,
        call: Call<'_, impl Serialize>,
        confirm: impl FnOnce() -> Option<()>,
    ) -> Option<T> {
        let Call {
            action,
            details,
            flags,
            timeout_ms,
            held,
        } = call;
        if action == "check" {
            if store.run().is_some()
                || run.namespace != store.namespace
                || run.direct.phase != Phase::Reserving
            {
                return None;
            }
        } else if store.run() != Some(run) {
            return None;
        }
        let allowed = match action {
            "up" => 60_000..=prepare::MAX_START_MS,
            "restart" => 60_000..=prepare::MAX_RESTART_MS,
            _ => 1..=300_000,
        };
        if !allowed.contains(&timeout_ms) {
            return None;
        }
        let request = Request {
            scope: Scope {
                project: &self.project.root,
                namespace: &run.namespace,
                branch: self.branch,
                owner: &run.owner,
                run: &run.run,
            },
            boot: run.direct.boot.as_deref(),
            timeout_ms,
            details,
        };
        let mut bytes = serde_json::to_vec(&request).ok()?;
        let output = (|| {
            if bytes.len() > 256 * 1024 {
                return None;
            }
            let mut command = runtime_command(
                self.binary,
                self.home,
                &["direct-vmm", "project", action, "--json"],
            )
            .ok()?;
            command.current_dir(&self.project.root);
            command.args(flags);
            if let Some(held) = held {
                held.share(&mut command);
            }
            super::boot::forward_direct(&mut command, action).ok()?;
            self.check(store)?;
            confirm()?;
            if action == "exec" {
                // Resolving the effective environment can take time. Recheck
                // selection before delivering the private request.
                self.check(store)?;
            } else {
                self.pin.check(self.binary)?;
                store.check()?;
            }
            Task::capture_bounded(
                &mut command,
                &bytes,
                self.signal,
                Duration::from_millis(request.timeout_ms + 10_000),
                2 * 1024 * 1024,
                16 * 1024,
            )
            .ok()
        })();
        bytes.fill(0);
        let result = output?;
        self.check(store)?;
        if !result.status.success() {
            host::explain_uncertain_owner(&result, self.home, &run.owner);
            if action == "up" && host::unconfirmed_service(&result) {
                store.unconfirmed();
            }
            return None;
        }
        serde_json::from_slice(&result.stdout).ok()
    }

    fn status(&self, store: &Store, run: &Run) -> Option<status::Status> {
        let reply: status::Status = self.request(store, run, "ps", Details::default())?;
        reply.check(run)?;
        Some(reply)
    }
}

#[derive(Debug, PartialEq)]
enum Operation<'a> {
    Ps,
    Exec(exec::Command<'a>),
    Logs { service: Option<&'a str>, tail: u16 },
}
impl<'a> Operation<'a> {
    fn select(cmd: &'a Invocation) -> Option<Self> {
        let mut flags = vec!["path", "project", "branch", "json", "no-interactive"];
        match cmd.path.as_str() {
            "exec" => Some(Self::Exec(exec::Command::parse(cmd)?)),
            "status" => {
                flags.extend(["all", "include-global", "meta"]);
                cmd.only(&flags).then_some(Self::Ps)
            }
            "ps" => {
                flags.extend(["wide", "timings", "timings-file"]);
                cmd.only(&flags).then_some(Self::Ps)
            }
            "logs" => {
                flags.extend(["no-follow", "@service", "tail"]);
                let service = cmd.value("@service");
                let tail = cmd.native_tail(false)?;
                (cmd.only(&flags)
                    && !cmd.follows_logs()
                    && service.is_none_or(crate::native::service_name))
                .then_some(Self::Logs { service, tail })
            }
            _ => None,
        }
    }

    fn execute(&self, client: &Client<'_>, store: &Store, run: &Run) -> Option<Reply> {
        client.check(store)?;
        let result = match self {
            #[cfg(direct_authored)]
            Self::Exec(command) if store.authored() => command.authored(client, store, run)?,
            Self::Exec(command) => {
                let home = super::selected_cli_home()?;
                if run.direct.phase != Phase::Running {
                    return None;
                }
                match command.prepare(client.project, &home, run, client.signal) {
                    Ok(input) => Reply::Exec(command.execute(client, store, run, &input, &home)?),
                    Err(message) => Reply::InvalidSelection(message),
                }
            }
            Self::Ps if matches!(run.direct.phase, Phase::Reserving | Phase::Starting) => {
                Reply::Ps(Box::new(status::Report::empty(
                    "pending",
                    Some(run.run.clone()),
                )))
            }
            Self::Ps => Reply::Ps(Box::new(client.status(store, run)?.report(run)?)),
            Self::Logs { service, tail } => {
                Reply::Logs(logs::Snapshot::read(client, store, run, *service, *tail)?)
            }
        };
        client.check(store)?;
        Some(result)
    }
}

enum Reply {
    InvalidSelection(&'static str),
    #[cfg(direct_authored)]
    ExternalInput(String),
    Exec(exec::Completion),
    Ps(Box<status::Report>),
    Logs(logs::Snapshot),
}

impl Reply {
    fn print(&self, cmd: &Invocation, signal: &AtomicUsize) -> io::Result<ExitCode> {
        let mut out = vec![];
        let mut err = vec![];
        match self {
            #[cfg(direct_authored)]
            Self::ExternalInput(message) => {
                return output::failure(cmd.flag("json"), "E_ENV_SOURCE_UNAVAILABLE", message);
            }
            Self::InvalidSelection(message) => {
                return output::failure(cmd.flag("json"), "E_CONFIG_INVALID", message);
            }
            Self::Exec(result) => return result.print(signal),
            Self::Ps(report) if cmd.flag("json") => return output::stream::result(report, signal),
            Self::Ps(report) => report.render(cmd.flag("wide"), &mut out)?,
            Self::Logs(snapshot) => snapshot.render(cmd.flag("json"), &mut out, &mut err)?,
        }
        if !err.is_empty() {
            output::stream::Writer::open(io::stderr(), signal)?.write(err)?;
        }
        if !out.is_empty() {
            output::stream::Writer::stdout(signal)?.write(out)?;
        }
        Ok(ExitCode::SUCCESS)
    }
}

/// Before the first launch distinguish a missing Native home from an empty
/// selection. A pool mapping, a pending operation or a changed selection
/// cannot be treated as an empty instance. Do not resolve managed values.
fn before_start(
    cmd: &Invocation,
    client: &Client<'_>,
    instance: &Instance,
    store: Option<&Store>,
    signals: &QuitSignals,
) -> Option<io::Result<ExitCode>> {
    if cmd.path == "open" {
        let target = || crate::compose::native_site(cmd, client.project, instance, client.home);
        let (site, before) = state::vacant(client, store, |before| {
            let site = target()?;
            (target()? == site).then_some((site, before))
        })?;
        return match site {
            Err(message) => Some(output::usage(cmd.flag("json"), "open", message)),
            Ok(site) => status::Report::empty(before, None).site(&site).show(
                cmd.flag("json"),
                site.notice.as_deref(),
                client.signal,
            ),
        };
    }
    if let Some(reason) = exec::selection_refusal(cmd) {
        state::vacant(client, store, Some)?;
        return Some(output::failure(false, "E_USAGE", reason));
    }
    if cmd.follows_logs() && cmd.value("@service").is_some() {
        state::vacant(client, store, Some)?;
        return crate::authored::unstarted_follow(cmd, signals);
    }
    let message = state::vacant(client, store, |before| {
        let missing = match cmd.path.as_str() {
            "exec" | "run" => {
                if !exec::command_options(cmd) {
                    return None;
                }
                crate::native::Arguments::with_service_default(cmd)?;
                if cmd.path == "exec" {
                    "Native project has not been started; dependency refresh requires a started project."
                } else {
                    "Native run currently requires a started project; run up first."
                }
            }
            "logs" => {
                if cmd.follows_logs()
                    && !cmd.only(&[
                        "follow",
                        "path",
                        "project",
                        "branch",
                        "tail",
                        "since",
                        "timestamps",
                        "json",
                        "no-interactive",
                    ])
                {
                    return None;
                }
                "Native project has not been started; no owned graph mapping exists."
            }
            _ => return None,
        };
        Some(if before == "runtime_not_set_up" {
            status::not_set_up()
        } else {
            missing
        })
    })?;
    Some(closed(cmd, message))
}

const SETTLED: &str = "An earlier hack command ended without releasing its lock on this project. Hack released the lock.";

/// Say which lock stopped this command. Use this only for a command that has not acted
/// yet, and never suggest removing a lock.
fn locked(holder: crate::saved::Holder) -> &'static str {
    use crate::saved::Holder;
    match holder {
        Holder::Working => {
            "Another hack command is still changing this project, or a request that it started is still running. This command did not start, stop or change the VM. Wait for the other one to finish, then retry."
        }
        Holder::Unknown => {
            "This project is locked, and the lock does not show whether its owner still runs. Hack kept the lock and did not start, stop or change the VM. Let every other hack command for this project finish, then retry. If the lock remains, leave .hack/.internal as it is: a VM or a lifecycle command can still be running."
        }
    }
}

/// Name the next step only when the command stopped at a known point.
fn refusal(store: Option<&Store>, stop: bool) -> &'static str {
    use crate::saved::direct::Refused;
    match store.and_then(Store::refused) {
        Some(Refused::Locked(holder)) => locked(holder),
        Some(Refused::Interrupted) if stop => {
            "The first start of this project was interrupted before it could start a VM, so there is nothing to stop. Run hack up to finish it."
        }
        Some(Refused::Interrupted) => {
            "An earlier start of this project was interrupted. Run hack down first, then hack up. The project's data is kept."
        }
        // The saved run is idle only after the runtime confirmed that this VM stopped.
        Some(Refused::Unconfirmed)
            if store
                .and_then(Store::run)
                .is_some_and(|run| run.direct.phase == Phase::Idle) =>
        {
            UNCONFIRMED
        }
        Some(Refused::Unconfirmed) | None => REFUSED,
    }
}

fn closed(cmd: &Invocation, message: &str) -> io::Result<ExitCode> {
    if cmd.flag("json") && cmd.follows_logs() {
        output::stream_error("E_UNEXPECTED", message)
    } else {
        output::closed(cmd.flag("json"), message)
    }
}

/// Only a parent of the configured Native directory may be an alias.
/// A pull can precede setup. Resolve the nearest existing parent without
/// creating missing directories or treating a dangling link as absent.
fn physical_home(path: &Path) -> Option<std::path::PathBuf> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return None;
    }
    for parent in path.parent()?.ancestors() {
        match parent.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            other => other.ok()?,
        };
        let directory = parent.canonicalize().ok()?;
        if !directory.is_dir() {
            return None;
        }
        let home = directory.join(path.strip_prefix(parent).ok()?);
        return match home.symlink_metadata() {
            Ok(info) if info.is_dir() => Some(home),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Some(home),
            _ => None,
        };
    }
    None
}

fn command_home(cmd: &Invocation) -> Option<std::path::PathBuf> {
    let path = selected_home()?;
    if cmd.path == "pull" {
        physical_home(&path)
    } else {
        Some(path)
    }
}

// Runtime selection precedes the legacy project handler. On unsupported
// hosts a configured Native project must never start Compose instead.
// Authored commands have their own format and option diagnostics.
fn unsupported_host(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !matches!(
        cmd.path.as_str(),
        "up" | "down" | "restart" | "ps" | "logs" | "exec" | "run" | "pull"
    ) || crate::settings::pending_candidate()
        || cmd.value("expect-compose-project").is_some()
        || crate::settings::var("HACK_AUTOSTART_LOGIN")? == "1"
    {
        return None;
    }
    let reason = super::platform_refusal()?;
    let project = Project::select_direct(cmd)?;
    let doc = Compose::settings(&project, project.engine_origin(cmd))?;
    if config::selected_engine(Some((&doc, &project.root)))? != Engine::Native
        || !project.unchanged()
    {
        return None;
    }
    let json = cmd.flag("json");
    if let Some(message) = crate::project::lifecycle_options(cmd, true) {
        return Some(output::usage(json, &cmd.path, message));
    }
    Some(if json && cmd.follows_logs() {
        output::stream_error("E_UNSUPPORTED_PLATFORM", &reason)
    } else {
        output::failure(json, "E_UNSUPPORTED_PLATFORM", &reason)
    })
}

fn start_detached(
    cmd: &Invocation,
    client: &Client<'_>,
    store: &Store,
) -> Option<io::Result<ExitCode>> {
    let project = client.project;
    let machine = cmd.flag("json");
    if store.authored()
        || !crate::inputs::absent(&project.dir.join(".internal/legacy-compose-adoption-v1"))
        || !cmd.only(&[
            "path",
            "project",
            "branch",
            "workdir",
            "env",
            "profile",
            "no-interactive",
            "detach",
            "json",
            "request-key",
            "timeout-ms",
            "stall-after-ms",
            "capture",
            "@service",
            "@cmd",
        ])
    {
        return None;
    }
    let foreground = crate::background::direct::parse(cmd)?;
    if let Some(message) = exec::selection_refusal(&foreground) {
        return Some(output::failure(machine, "E_USAGE", message));
    }
    if exec::Command::parse(&foreground).is_none() {
        return Some(output::failure(machine, "E_USAGE", exec::UNSUPPORTED));
    }
    let receipt = store.dashboard()?;
    let definition = definition::Definition::read(cmd, project)?;
    let plan =
        crate::background::Plan::direct(cmd, project, client.branch, definition.name(), receipt)?;
    Some(plan.start(cmd, false, client.signal, || {
        client.check(store).is_some()
            && crate::inputs::absent(&project.dir.join(".internal/legacy-compose-adoption-v1"))
            && definition::Definition::read(cmd, project)
                .is_some_and(|current| current.name() == definition.name())
    }))
}

pub(crate) fn bound(
    cmd: &Invocation,
    exe: &Path,
    delivery: &crate::background::direct::Delivery,
) -> Option<io::Result<ExitCode>> {
    if !exec::command_options(cmd) || cmd.flag("detach") {
        return None;
    }
    selected(cmd, exe, crate::tui::Request::Public, Some(delivery))
}

pub(crate) fn dispatch(
    cmd: &Invocation,
    exe: &Path,
    request: crate::tui::Request<'_>,
) -> Option<io::Result<ExitCode>> {
    selected(cmd, exe, request, None)
}

fn selected(
    cmd: &Invocation,
    exe: &Path,
    request: crate::tui::Request<'_>,
    delivery: Option<&crate::background::direct::Delivery>,
) -> Option<io::Result<ExitCode>> {
    let dashboard = match request {
        crate::tui::Request::Direct(key) => Some(key),
        _ => None,
    };
    let shell = match request {
        crate::tui::Request::Shell(key) => Some(key),
        _ => None,
    };
    if shell.is_some() {
        #[cfg(not(direct_stream))]
        return None;
        #[cfg(direct_stream)]
        if cmd.path != "exec" || !exec::stream::selected(cmd) {
            return None;
        }
    }
    if host::pool() {
        return on_host(cmd, exe, dashboard, shell, request, delivery);
    }
    if !host::available(exe) || host::selects_compose_project(cmd) != Some(true) {
        return unsupported_host(cmd);
    }
    on_host(cmd, exe, dashboard, shell, request, delivery).or_else(|| host::refuse_pool(cmd))
}

fn on_host(
    cmd: &Invocation,
    exe: &Path,
    dashboard: Option<&str>,
    shell: Option<&str>,
    request: crate::tui::Request<'_>,
    delivery: Option<&crate::background::direct::Delivery>,
) -> Option<io::Result<ExitCode>> {
    let since = std::time::Instant::now();
    let refusal = exec::selection_refusal(cmd);
    let invalid = options::Refusal::select(cmd);
    let service_options = exec::command_options(cmd);
    let detached = matches!(cmd.path.as_str(), "exec" | "run") && cmd.flag("detach");
    let operation = if service_options
        || detached
        || refusal.is_some()
        || invalid.is_some()
        || (cfg!(direct_project) && prepare::supported(cmd))
        || cmd.follows_logs()
        || matches!(cmd.path.as_str(), "open" | "run")
        || cfg!(direct_project) && pull::supported(cmd)
    {
        None
    } else {
        Some(Operation::select(cmd)?)
    };
    let project = Project::select_direct(cmd)?;
    let start = project.engine_origin(cmd);
    let settings = definition::settings(&project, start)?;
    if config::selected_engine(Some((&settings, &project.root)))? != Engine::Native {
        return None;
    }
    if matches!(cmd.path.as_str(), "up" | "restart" | "pull")
        && let Err(message) = super::boot::PoolBoot::read()
    {
        return Some(output::failure(
            cmd.flag("json"),
            "E_CONFIG_INVALID",
            message,
        ));
    }
    standard_transport()?;
    // Selection may have inspected a linked checkout to identify its
    // engine. Refuse that link before opening a store or asking a registry.
    if pull::supported(cmd)
        && (project.origin(cmd) != start || selected_home()?.components().as_path().is_symlink())
    {
        return Some(pull::failed(cmd));
    }
    let home = command_home(cmd)?;
    let binary = bundled(exe)?;
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    #[cfg(direct_authored)]
    let mut owned = false;
    let answer = (|| {
        let select = |signal: &AtomicUsize| {
            #[cfg(direct_authored)]
            if definition::authored(&settings) {
                return Instance::authored(cmd).map(Ok);
            }
            Instance::select_direct(cmd, &project, &settings, signal)
        };
        let instance = match select(signal)? {
            Ok(instance) => instance,
            Err(_) if host::pool() => return None,
            Err(message) => return Some(output::usage(cmd.flag("json"), &cmd.path, message)),
        };
        let branch = instance.branch.as_deref();
        let authority = || {
            standard_transport()?;
            (project.unchanged()
                && command_home(cmd)? == home
                && bundled(exe)? == binary
                && (cmd.path != "pull" || project.origin(cmd) == start))
                .then_some(())
        };
        let validate = || {
            authority()?;
            // The selected root may still exist even after a nearer project
            // appears under --path or the current directory.
            (Project::select_direct(cmd)? == project
                && definition::settings(&project, start)? == settings
                && config::selected_engine(Some((&settings, &project.root)))? == Engine::Native
                && select(&AtomicUsize::new(0))?.ok()? == instance)
                .then_some(())
        };
        let Some(pin) = RuntimeFile::pin_executable(&binary, true) else {
            return Some(closed(cmd, REFUSED));
        };
        let client = Client {
            project: &project,
            branch,
            home: &home,
            binary: &binary,
            pin,
            signal,
            validate: &validate,
            authority: &authority,
        };
        // These commands decline before they act. Without a shared pool, no other engine
        // can say that a lock is the reason.
        let explain = || {
            let holder = (!host::pool() && !definition::authored(&settings))
                .then(|| crate::saved::direct::holder(&project, branch))??;
            Some(closed(cmd, locked(holder)))
        };
        #[cfg(direct_authored)]
        let initial_restart = if definition::authored(&settings) {
            match authored::select(cmd, &client, &settings) {
                Some(authored::Decision::Other) => return None,
                Some(authored::Decision::Direct) => {
                    owned = true;
                    None
                }
                Some(authored::Decision::Fresh) => None,
                Some(authored::Decision::InitialRestart(empty)) => Some(*empty),
                None => return Some(closed(cmd, REFUSED)),
            }
        } else {
            None
        };
        #[cfg(not(direct_authored))]
        let initial_restart = None;
        if let Some(invalid) = invalid {
            if invalid.needs_direct_run() {
                // A pool can start selected services and remove confirmed
                // volumes. Neither refusal applies without a Direct receipt.
                let store = Store::open(&project, &home, branch, false);
                if cmd.path == "logs"
                    && !definition::authored(&settings)
                    && store.as_ref().and_then(Store::run).is_none()
                {
                    state::vacant(&client, store.as_ref(), Some)?;
                } else {
                    let store = store?;
                    store.run()?;
                    client.check(&store)?;
                }
            }
            return Some(invalid.show(cmd, definition::authored(&settings)));
        }
        // Reuse the same read selection for both first-use refusals and
        // commands bound to a run. Lifecycle and pull have their own locks.
        let store = if matches!(
            cmd.path.as_str(),
            "open" | "run" | "exec" | "logs" | "ps" | "status"
        ) {
            Store::open(&project, &home, branch, false)
        } else {
            None
        };
        if let Some(bound) = delivery {
            let selected = store.as_ref()?;
            if selected.authored()
                || !crate::inputs::absent(&project.dir.join(".internal/legacy-compose-adoption-v1"))
            {
                return None;
            }
            selected.dashboard_matches(Some(&bound.key))?;
            client.check(selected)?;
        }
        if detached {
            let selected = store.as_ref()?;
            selected.run()?;
            client.check(selected)?;
            return Some(
                start_detached(cmd, &client, selected).unwrap_or_else(|| closed(cmd, REFUSED)),
            );
        }
        if matches!(request, crate::tui::Request::Public)
            && !definition::authored(&settings)
            && matches!(cmd.path.as_str(), "open" | "run" | "exec" | "logs")
            && store.as_ref().and_then(Store::run).is_none()
        {
            return before_start(cmd, &client, &instance, store.as_ref(), &signals);
        }
        #[cfg(direct_stream)]
        if refusal.is_none() && exec::stream::selected(cmd) {
            let store = store?;
            let run = store.run()?;
            return Some(exec::stream::execute(
                cmd, &client, &store, run, shell, delivery,
            ));
        }
        if cmd.path == "run" || refusal.is_some() {
            let store = store?;
            // A graph one-off belongs to a pool mapping. A direct boot has
            // no such graph, including when it still owns data while idle.
            store.run()?;
            return Some(output::failure(
                cmd.flag("json"),
                "E_USAGE",
                refusal.unwrap_or("Direct VM projects cannot start a separate one-off container yet. No command ran. To use a running service, use hack exec <service> -- <command>."),
            ));
        }
        if cmd.path == "pull" {
            return pull::run(cmd, &client).or_else(explain);
        }
        if cmd.path == "open" {
            let store = store?;
            store.dashboard_matches(dashboard)?;
            let run = store.run()?;
            #[cfg(direct_authored)]
            if definition::authored(&settings) {
                return authored::open(cmd, &client, &store, run);
            }
            let target = || crate::compose::native_site(cmd, &project, &instance, &home);
            let site = match target()? {
                Ok(site) => site,
                Err(message) => return Some(output::usage(cmd.flag("json"), "open", message)),
            };
            let result = (|| {
                let report = client.status(&store, run)?.report(run)?;
                if target()?.ok()? != site {
                    return None;
                }
                let route = report.open_site(&site, &client, run);
                client.check(&store)?;
                route.show(cmd.flag("json"), site.notice.as_deref(), signal)
            })();
            return Some(result.unwrap_or_else(|| closed(cmd, REFUSED)));
        }
        if cmd.follows_logs() {
            let store = store?;
            store.dashboard_matches(dashboard)?;
            return Some(logs::follow(cmd, &client, &store, store.run()?));
        }
        let operation = if service_options {
            // Only the service protocol is known before selection. The
            // narrower guest frame limit applies only to an owned VM.
            let Some(operation) = Operation::select(cmd) else {
                let bound = store.as_ref()?;
                bound.run()?;
                client.check(bound)?;
                return Some(output::failure(false, "E_USAGE", exec::UNSUPPORTED));
            };
            operation
        } else if let Some(operation) = operation {
            operation
        } else {
            return lifecycle::run(cmd, exe, &client, since, dashboard, initial_restart)
                .or_else(explain);
        };
        let mut timing = crate::authored::timings::Finite::prepare(cmd, &home)?;
        if matches!(operation, Operation::Ps) && store.as_ref().and_then(Store::run).is_none() {
            let Some(report) = status::Report::before_start(&client, store.as_ref(), cmd) else {
                return explain();
            };
            return Some(timing.finish(Some(signal), false, || {
                Reply::Ps(Box::new(report)).print(cmd, signal)
            }));
        }
        let store = store?;
        let run = store.run()?;
        // Image acquisition belongs to startup. An exec against a saved
        // boot still validates its service and fresh environment, even if
        // the next startup will need a build.
        let answer = timing
            .observe(|| operation.execute(&client, &store, run))
            .and_then(|mut reply| {
                if let Some(bound) = delivery
                    && matches!(reply, Reply::Exec(_))
                {
                    bound.confirm();
                }
                if let Reply::Ps(report) = &mut reply {
                    if matches!(request, crate::tui::Request::Status) {
                        report.dashboard = Some(store.dashboard()?);
                        if cfg!(direct_stream) {
                            report.identify_shells();
                        }
                    }
                    report.observe(&client, &store, run, cmd);
                    report.supplement(&client, cmd, Some(run))?;
                    client.check(&store)?;
                }
                Some(reply)
            });
        Some(timing.finish(Some(signal), answer.is_none(), || {
            match (interrupted_exit(signal), answer) {
                (Some(code), _) => Ok(code),
                (_, Some(reply)) => reply.print(cmd, signal),
                (_, None) => closed(cmd, REFUSED),
            }
        }))
    })();
    #[cfg(direct_authored)]
    let answer = answer.or_else(|| owned.then(|| closed(cmd, REFUSED)));
    interrupted_exit(signal).map(Ok).or(answer)
}
