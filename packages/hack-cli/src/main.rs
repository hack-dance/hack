mod activity;
mod agent;
mod authored;
mod background;
mod candidate_lease;
mod cli;
mod compose;
mod config;
mod cpu;
mod crash;
mod daemon;
mod dev;
mod disk;
mod doctor;
mod host;
mod inputs;
mod installation;
mod launcher;
mod legacy_env;
mod log_pipe;
mod mac_trust;
mod mcp;
mod native;
mod output;
mod private_files;
mod process;
mod project;
mod projects;
mod prompt;
mod proxy;
#[cfg(test)]
#[path = "../tests/common/pty.rs"]
mod pty;
mod registry_lock;
mod routes;
mod saved;
mod secrets;
mod session;
mod settings;
mod shared_host;
mod standard;
mod terminal;
mod tui;
mod update;
mod upgrade;
mod version;
mod worktree;

use cli::{CLI, Invocation};
use std::{env, io, path::Path, process::ExitCode};

/// A command can decline only before doing any work. Once selected it owns the
/// result, including failures, interruption, and a reader closing its pipe.
fn dispatch(
    cmd: &Invocation,
    exe: &Path,
    request: tui::Request<'_>,
) -> Option<io::Result<ExitCode>> {
    if cmd.flag("version") {
        return Some(version::print(exe, false).map(|()| ExitCode::SUCCESS));
    }
    if cmd.flag("help") || cmd.path == "help" || !cmd.handler {
        let page = CLI.help(cmd, &launcher::display_name(exe)?)?;
        let ok = cmd.flag("help") || cmd.path == "help";
        return Some(output::text(&page).map(|()| {
            if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }));
    }
    // Match shared selector validation before positionals, activation,
    // discovery, or an executable handoff. A mistaken KEY=VALUE must never
    // become a lookup, an error containing its value or a child's argument.
    if cmd.selection.shared_env
        && cmd
            .value("env")
            .is_some_and(|v| config::overlay(v).is_none())
    {
        return output::argument(cmd, exe, project::ENV_USAGE);
    }
    if cmd.selection.shared_project
        && let Some(value) = cmd.value("project")
        && let Err(message) = project::selector(value)
    {
        return output::argument(cmd, exe, message);
    }
    if let Some(name) = cmd.missing_required {
        return output::argument(cmd, exe, &format!("Missing required argument: {name}"));
    }
    if cmd.path == "update" {
        return update::run(cmd, exe);
    }
    let environment = cmd.path.starts_with("env ")
        || cmd.path.starts_with("secrets ")
        || cmd.path.starts_with("host ");
    // Foreground hackd reads the inventory in this process. Activate the
    // same home that a detached start passes to its child.
    let home_only = environment
        || (cmd.path == "daemon start" && cmd.flag("foreground"))
        || cmd.path.starts_with("branch ")
        || cmd.path.starts_with("commands ")
        || matches!(
            cmd.path.as_str(),
            "crash-capture" | "config show" | "config apply" | "config import"
        );
    // These handlers already resolve the private home for each client. Keep
    // the envelope intact for daemon ownership and tmux delivery checks.
    let scoped_client = matches!(cmd.path.as_str(), "activity" | "log-pipe" | "session")
        || cmd.path.starts_with("session ")
        || cmd.path.starts_with("daemon ")
        || cmd.path.starts_with("project ")
        || cmd.path == "config plan";
    // A single-value lookup uses the same non-disclosing error for
    // selector, launch and lookup failures, including a pending launcher.
    if environment
        && let Some(refusal) = &cmd.selection.sensitive_error
        && (!settings::valid_candidate() || settings::activated_cli_home().is_err())
    {
        output::diagnostic(refusal);
        return Some(Ok(ExitCode::FAILURE));
    }
    if !settings::valid_candidate() {
        // Only commands that take the candidate launch envelope may reject
        // it. Other transports (including MCP stdio) own their handshake.
        return (home_only
            || scoped_client
            || cmd.path.starts_with("global ")
            || matches!(cmd.path.as_str(), "dev" | "service add" | "doctor")
            || compose::legacy_commands::requires_compose(&cmd.path)
            || matches!(
                cmd.path.as_str(),
                "config get" | "config set" | "config validate"
            ))
        .then(|| {
            output::failure(
                cmd.flag("json"),
                "E_CONFIG_INVALID",
                "Invalid candidate home selection.",
            )
        });
    }
    if scoped_client {
        if let Err(message) = settings::activated_cli_home() {
            return Some(output::failure(
                cmd.flag("json"),
                "E_CONFIG_INVALID",
                message,
            ));
        }
        if let Some(message) = settings::candidate_home_error() {
            return Some(output::closed(cmd.flag("json"), message));
        }
    }
    // runtime.engine selects the installation itself. Read and write it in
    // the caller's scope. Other settings follow the selected installation.
    if settings::pending_candidate()
        && matches!(cmd.path.as_str(), "config get" | "config set")
        && settings::trim(cmd.value("@key")?) != "runtime.engine"
    {
        let engine = match config::checked_engine(None)? {
            Ok(choice) => choice.unwrap_or(config::Engine::Native),
            Err(message) => {
                return Some(output::failure(
                    cmd.flag("json"),
                    "E_CONFIG_INVALID",
                    message,
                ));
            }
        };
        return launcher::activate_candidate(exe, cmd.flag("json"), engine);
    }
    if settings::pending_candidate() && (home_only || cmd.path == "dev") {
        let engine = if home_only {
            config::Engine::Native
        } else {
            match standard::candidate::project_engine(cmd)? {
                Ok(engine) => engine,
                Err(error) => return Some(error.show(false)),
            }
        };
        return launcher::activate_candidate(exe, cmd.flag("json"), engine);
    }
    if let Err(error) = standard::prepare(cmd, exe)? {
        return Some(error.show(cmd.flag("json")));
    }
    dispatch_selected(cmd, exe, request)
}

fn dispatch_selected(
    cmd: &Invocation,
    exe: &Path,
    request: tui::Request<'_>,
) -> Option<io::Result<ExitCode>> {
    if matches!(request, tui::Request::Shell(_) | tui::Request::Direct(_)) {
        // A bound request must never reach a different backend.
        return native::direct::dispatch(cmd, exe, request);
    }
    if let Some(message) = project::progress_usage(cmd) {
        return Some(output::usage(cmd.flag("json"), &cmd.path, message));
    }
    if matches!(cmd.path.as_str(), "exec" | "run")
        && let Some(result) = background::preflight(cmd)
    {
        return Some(result);
    }
    if cmd.path == "ps" && cmd.flag("copies") && matches!(request, tui::Request::Public) {
        return projects::copies::list(cmd, exe);
    }
    if compose::legacy_commands::requires_compose(&cmd.path) {
        if !matches!(request, tui::Request::Public) {
            return None;
        }
        return compose::legacy_commands::run(cmd, exe);
    }
    if standard::adopted().is_some() {
        return config::import::adoption::service(cmd, exe, request);
    }
    if let Some(target) = standard::native_project() {
        if matches!(request, tui::Request::Retained(_)) {
            return None;
        }
        // Preserve the standard engine decision on every exit. In
        // particular a command unsupported by a Direct VM must not reach
        // a Compose writer just because no engine override was set.
        return match target {
            _ if cmd.path == "doctor" => doctor::execute(cmd, exe),
            _ if cmd.path == "projects" => projects::observe(cmd, exe),
            _ if cmd.path == "exec-sessions" => native::run(cmd, exe),
            standard::NativeProject::Legacy => native::direct::dispatch(cmd, exe, request),
            standard::NativeProject::Authored => {
                #[cfg(direct_authored)]
                if let Some(result) = native::direct::dispatch(cmd, exe, request) {
                    return Some(result);
                }
                if cmd.path == "open" {
                    authored::open(cmd, exe)
                } else {
                    authored::dispatch(cmd, exe)
                }
            }
        };
    }
    if let Some(result) = compose::refuse_remote(cmd) {
        return Some(result);
    }
    if let Some(result) = config::import::adoption::service(cmd, exe, request) {
        return Some(result);
    }
    if matches!(request, tui::Request::Retained(_)) {
        return None;
    }
    if let Some(result) = native::direct::dispatch(cmd, exe, request) {
        return Some(result);
    }
    match cmd.path.as_str() {
        path if path.starts_with("upgrade ") => upgrade::run(cmd, exe),
        "mcp serve" => Some(mcp::serve(exe)),
        "version" => Some(version::print(exe, cmd.flag("json")).map(|()| ExitCode::SUCCESS)),
        "exec-sessions"
        | "native disk-usage"
        | "native temp-aliases"
        | "native recover"
        | "native setup"
        | "native prepare-share" => native::run(cmd, exe),
        "dev" => dev::dev(cmd),
        "commands show" | "commands read" | "commands cancel" => background::run(cmd),
        "usage" => compose::usage(cmd),
        "activity" => activity::show(cmd),
        "crash-capture" => crash::run(cmd, exe),
        "doctor" => doctor::execute(cmd, exe),
        "global dns preview"
        | "global dns activate"
        | "global dns deactivate"
        | "global cert"
        | "global logs"
        | "global ca"
        | "global status"
        | "global authorize"
        | "global install"
        | "global trust"
        | "global up"
        | "global down"
        | "global logs-reset" => compose::global::run(cmd, exe),
        "daemon" => Some(output::usage(
            cmd.flag("json"),
            "daemon",
            &format!(
                "Missing subcommand for {} daemon",
                launcher::display_name(exe)?
            ),
        )),
        "daemon status" | "daemon metrics" => daemon::read(cmd),
        "the planet" => Some(tui::planet::run(cmd)),
        "daemon install" | "daemon uninstall" | "daemon start" | "daemon restart"
        | "daemon stop" | "daemon clear" => daemon::control::control(cmd),
        "daemon logs" => daemon::logs(cmd),
        "status" => projects::observe_status(cmd, exe),
        "projects" => projects::observe(cmd, exe),
        "projects prune" => compose::prune(cmd),
        "service add" => project::add_service(cmd, exe),
        "project owner show" | "project target" | "project task list" | "project task inspect" => {
            project::inspect(cmd, exe)
        }
        "autostart add" | "autostart remove" | "autostart pause" | "autostart resume" => {
            projects::change_autostart(cmd)
        }
        "autostart run" => projects::run_autostart(cmd),
        "autostart list" => projects::list_autostart(cmd),
        "resources list" => compose::list_resources(cmd, exe),
        "resources remove" => compose::remove(cmd),
        "internal extra-hosts list" | "internal extra-hosts set" | "internal extra-hosts unset" => {
            compose::extra_hosts(cmd)
        }
        "branch list" | "branch add" | "branch open" | "branch remove" => compose::branches(cmd),
        "open" => compose::open(cmd).or_else(|| authored::open(cmd, exe)),
        "pull" => compose::pull(cmd).or_else(|| authored::dispatch(cmd, exe)),
        "ps" => compose::ps(cmd).or_else(|| authored::dispatch(cmd, exe)),
        "exec" => compose::execute(cmd).or_else(|| authored::dispatch(cmd, exe)),
        "logs" => compose::logs(cmd).or_else(|| authored::dispatch(cmd, exe)),
        "run" => compose::one_off(cmd).or_else(|| authored::dispatch(cmd, exe)),
        "down" | "up" | "restart" => compose::scoped(cmd).or_else(|| authored::dispatch(cmd, exe)),
        "tui" => Some(tui::run(cmd, exe)),
        "log-pipe" => log_pipe::run(cmd),
        path if path == "session" || path.starts_with("session ") => session::run(cmd),
        "setup migrate" | "setup cursor" | "setup claude" | "setup agents" | "setup sync"
        | "setup tmux" | "setup codex" | "setup mcp" | "mcp install" | "agent prime"
        | "agent patterns" | "agent init" | "agent onboard" | "mcp print" => agent::print(cmd),
        "env shell" | "host shell" | "host ps" | "host exec" | "env exec" => host::run(cmd, exe),
        "secrets get" | "secrets set" | "secrets delete" | "secrets retire-store" => {
            secrets::run(cmd)
        }
        "env add" | "env set" | "env unset" => config::mutate_environment(cmd, exe),
        "env protect" => config::protect(cmd, exe),
        "env migrate" => config::migrate(cmd),
        "env materialize" => config::materialize(cmd),
        "env hydrate" => config::hydrate(cmd, exe),
        "env apply" => config::apply(cmd, exe),
        "env backend status" => config::backend_status(cmd),
        "env backend use" => config::backend_use(cmd),
        "env fix-perms" => config::repair(cmd),
        "env overlay" | "env backend" => config::environment_menu(cmd),
        "env overlay add" => config::add_overlay(cmd, exe),
        "env overlay list" => config::list_overlays(cmd, exe),
        "env list" | "env explain" | "env get" => config::inspect_environment(cmd, exe),
        "config adopt" => config::import::adoption::run(cmd),
        "config import" => config::import::run(cmd),
        "config show" => config::editor::show(cmd),
        "config apply" => config::editor::patch::run(cmd, exe),
        "config validate" if cmd.flag("stdin") => config::editor::patch::run(cmd, exe),
        "config get" => config::get(cmd, exe),
        "init" => config::init(cmd, exe),
        "config set" => config::set(cmd, exe),
        "config validate" | "config plan" => config::inspect(cmd, exe),
        _ => None,
    }
}

fn main() -> ExitCode {
    // SAFETY: this is the first work in this process. No workers exist.
    if unsafe { candidate_lease::initialize() }.is_none() {
        output::diagnostic("Could not retain the candidate launch lock.");
        return ExitCode::FAILURE;
    }
    // SAFETY: no worker has been started.
    unsafe { cpu::initialize() }
    let status = run();
    cpu::finish(status);
    status
}

fn run() -> ExitCode {
    // Darwin can return the invocation symlink from _NSGetExecutablePath.
    // Resolve it before looking up any sibling. Local-bin installations point
    // at archive/hack-rust and the archive's companion is archive/hack.
    let Ok(exe) = env::current_exe().and_then(|p| p.canonicalize()) else {
        output::diagnostic("Could not resolve the running Hack executable.");
        return ExitCode::FAILURE;
    };
    let argv: Vec<_> = env::args_os().skip(1).collect();
    if argv.len() == 1 && argv[0] == shared_host::GATE {
        shared_host::worker();
        return ExitCode::FAILURE;
    }
    if argv
        .first()
        .is_some_and(|arg| arg == hack_lifecycle_supervisor::HANDSHAKE)
    {
        return match output::text(hack_lifecycle_supervisor::VERSION) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    if argv
        .first()
        .is_some_and(|arg| arg == hack_runtime_core::provider::shared_https::OWNER_ARGUMENT)
    {
        return if native::https::run(&exe, &argv[1..]).is_some() {
            ExitCode::SUCCESS
        } else {
            output::diagnostic(
                "Shared native HTTPS owner failed. Retained ownership requires inspection.",
            );
            ExitCode::FAILURE
        };
    }
    if argv.len() == 1 && argv[0] == native::direct::owner::ARG {
        return if native::direct::host::available(&exe)
            && native::direct::owner::worker(&exe).is_some()
        {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if argv.first().is_some_and(|arg| arg == authored::fresh::ARG) {
        return if authored::fresh::worker(&exe, &argv[1..]).is_some() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if argv.first().is_some_and(|v| v == background::direct::ARG) {
        return background::direct::foreground(&exe, &argv[1..]).unwrap_or_else(|| {
            output::diagnostic(
                "The original Direct VM command could not be confirmed. Hack did not retry it.",
            );
            ExitCode::FAILURE
        });
    }
    if argv.first().is_some_and(|v| v == background::ARG) {
        return if argv.len() == 2 && argv[1].to_str().and_then(background::worker).is_some() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if argv.first().is_some_and(|arg| {
        arg == compose::lifecycle_worker::PANE || arg == compose::lifecycle_worker::COMMAND
    }) {
        return compose::lifecycle_worker::run(&argv).unwrap_or(ExitCode::FAILURE);
    }
    if argv.len() == 1 && argv[0] == session::delivery::SERVE {
        return if session::delivery::serve().is_some() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if argv
        .first()
        .is_some_and(|v| v == session::delivery::RECEIVE)
    {
        return session::delivery::run(&argv[1..]).unwrap_or(ExitCode::FAILURE);
    }
    if argv.len() == 1 && argv[0] == host::leader::ARG {
        return host::leader::main();
    }
    // The diagnostics owner must finalize its report descriptors, even on
    // early returns. Keep the original process for these invocations.
    let Some((request, argv)) = tui::Request::parse(&argv) else {
        return ExitCode::FAILURE;
    };
    let invocation = CLI.interpret(argv);
    let command = match &invocation {
        Some(cli::Parsed::Command(cmd)) => Some(cmd.path.as_str()),
        _ => None,
    };
    if let Some(result) = match &invocation {
        Some(cli::Parsed::Command(cmd)) => {
            dispatch(cmd, &exe, request).or_else(|| project::selection_error(cmd))
        }
        Some(cli::Parsed::Usage {
            command,
            json,
            message,
        }) => output::argument_mode(command, &exe, *json, message),
        None => None,
    } {
        return match result {
            Ok(status) => status,
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
            Err(_) => {
                output::diagnostic("Could not write Hack output.");
                ExitCode::FAILURE
            }
        };
    }
    if matches!(request, tui::Request::Direct(_)) {
        output::diagnostic(
            "The selected VM project changed or is unavailable. Refresh the dashboard.",
        );
        return ExitCode::FAILURE;
    }
    if matches!(request, tui::Request::Shell(_)) {
        output::diagnostic("The selected VM service is unavailable. Refresh the dashboard.");
        return ExitCode::FAILURE;
    }
    if matches!(request, tui::Request::Retained(_)) {
        output::diagnostic("Adopted project changed. Refresh status and try again.");
        return ExitCode::FAILURE;
    }
    let error = launcher::compatibility(&exe, argv, command);
    output::diagnostic(&format!(
        "Cannot start the Hack compatibility executable ({error}). Reinstall the complete CLI bundle."
    ));
    ExitCode::from(127)
}
