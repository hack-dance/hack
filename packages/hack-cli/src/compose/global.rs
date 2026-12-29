//! Global Compose commands use the machine home directly. Project files,
//! profiles, managed values and local branch selection do not participate.
mod admin;
pub(crate) mod archive;
pub(crate) use observe::default_dns;
#[cfg(target_os = "linux")]
pub(crate) use observe::installation_dns;
mod cert;
mod change;
mod dns;
pub(crate) use dns::doctor_route;
mod logs;
mod observe;
pub(super) use observe::logging_enabled;
mod stop;
mod up;
pub(crate) use up::install::networks::subnet as has_subnet;

use crate::{
    cli::Invocation,
    host::Program,
    inputs, output,
    process::{self, Inherited, QuitSignals, Task, interrupted_exit},
    settings,
};
use std::{
    io,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    sync::atomic::AtomicUsize,
    time::Duration,
};

static ASSETS: std::sync::LazyLock<serde_json::Value> = std::sync::LazyLock::new(|| {
    serde_json::from_str(include_str!("../../global-assets.json")).expect("generated global assets")
});

fn slim(feature: &str) -> io::Result<ExitCode> {
    output::diagnostic(&format!(
        "hack {feature} is unavailable in slim execution mode.\nSlim mode is intended for managed Codex or CI containers and skips the machine-level Hack stack.\nSkipped surfaces: Caddy, CoreDNS, Loki, Grafana, local CA/TLS bootstrap, and Docker event watching."
    ));
    if feature == "global install" {
        output::diagnostic(
            "Next: Slim mode runs no proxy, so there is nothing to install. Use `hack env exec --service <service> -- <command>` to run host commands with the project's env. See https://hack.foo/docs/v5/guides/cloud-codex",
        );
    }
    Ok(ExitCode::FAILURE)
}

fn probe(command: &mut Command, signal: &AtomicUsize) -> Option<String> {
    String::from_utf8(Task::inspect(command, signal, Duration::from_secs(15))?).ok()
}

fn inherited(command: &mut Command, signal: &AtomicUsize) -> io::Result<u8> {
    let events = Inherited::listen()?;
    if interrupted_exit(signal).is_some() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    events.wait(command.spawn()?)
}

struct Stack {
    context: Option<String>,
    docker: String,
    home: PathBuf,
}
impl Stack {
    fn command(&self) -> Command {
        let mut command = process::tool(&self.docker);
        if let Some(context) = &self.context {
            command.env("DOCKER_CONTEXT", context);
        }
        command
    }
    fn compose(&self, service: &str) -> Command {
        let dir = self.home.join(service);
        let mut command = self.command();
        command
            .current_dir(&dir)
            .args(["compose", "-f"])
            .arg(dir.join("docker-compose.yml"));
        command
    }
}

fn status_hint(native: bool) -> &'static str {
    if native {
        "Native selected. To inspect the shared stack, repeat this check with HACK_RUNTIME_BACKEND=compose"
    } else {
        "run: hack global install"
    }
}

pub(crate) fn run(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    use crate::config::Engine;
    let pending = settings::pending_candidate();
    let configured = match crate::config::checked_engine(None)? {
        Ok(engine) => engine,
        Err(message) => {
            return Some(output::failure(
                cmd.flag("json"),
                "E_CONFIG_INVALID",
                message,
            ));
        }
    };
    let mut native = configured.map_or(pending, |engine| engine == Engine::Native);
    if let Some(identity) = crate::standard::identity() {
        // Global starts have no project inventory. A pinned Compose
        // request skips capability discovery and the automatic probe.
        let starting =
            matches!(cmd.path.as_str(), "global up" | "global install") && !cmd.flag("plan");
        if configured.is_none() && !pending {
            let available = crate::standard::binary(exe, identity).is_some();
            native = match crate::standard::machine(available)? {
                Ok((engine, _)) => engine == "native",
                Err(error) => return Some(error.show(cmd.flag("json"))),
            };
            if starting
                && !native
                && let Err(error) = super::evidence::check_global_start()?
            {
                return Some(error.show(cmd.flag("json")));
            }
        }
        if starting && native {
            return Some(output::usage(
                cmd.flag("json"),
                &cmd.path,
                &format!(
                    "Use hack native setup for native. For the shared Compose proxy, run HACK_RUNTIME_BACKEND=compose hack {}.",
                    cmd.path
                ),
            ));
        }
    }
    // Refuse a standard Native start before binding homes, just like the
    // launcher. A Compose choice must retain the original global directory.
    if pending {
        let engine = if native {
            Engine::Native
        } else {
            Engine::Compose
        };
        return crate::launcher::activate_candidate(exe, cmd.flag("json"), engine);
    }
    if cmd.path.starts_with("global dns ") {
        return dns::run(cmd, exe, native);
    }
    let restricted = matches!(
        settings::var("HACK_EXECUTION_MODE")?
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "slim" | "codex"
    );
    if matches!(cmd.path.as_str(), "global install" | "global trust") {
        if native
            && cmd.flag("json") == cmd.flag("plan")
            && let Some(reason) = crate::native::platform_refusal()
        {
            return Some(output::failure(
                cmd.flag("json"),
                "E_UNSUPPORTED_PLATFORM",
                &reason,
            ));
        }
        if cmd.flag("json") || cmd.flag("plan") {
            return admin::run(cmd, native, restricted);
        }
        if native {
            if cmd.path == "global trust" {
                output::diagnostic(
                    "WARN: Native trust needs an exact reviewed HTTPS origin. Run hack doctor --fix --browser-url https://your-app.hack.local while its native app is running. No Docker-era CA was installed.",
                );
                return Some(Ok(ExitCode::FAILURE));
            }
            output::diagnostic(
                "ERROR: Native global DNS/TLS installation needs a scoped host-domain plan; hack global install would start the Docker stack and may change v4 routing. Use hack doctor --browser-url https://your-app.hack.local to verify the current native route.",
            );
            return Some(Ok(ExitCode::FAILURE));
        }
    }
    if cmd.path == "global status" && cmd.flag("observe") {
        if !cmd.only(&["json", "observe", "no-interactive"]) {
            return None;
        }
        let home = settings::absolute(&settings::home()?)?;
        let signals = QuitSignals::listen().ok()?;
        return Some(observe::run(
            cmd,
            home,
            status_hint(native),
            &signals.status,
        ));
    }
    if cmd.path == "global authorize" {
        if cfg!(target_os = "macos") || !cmd.only(&["no-interactive"]) {
            return None;
        }
        output::diagnostic("WARN: DNS authorization setup is only available on macOS");
        return Some(Ok(ExitCode::FAILURE));
    }
    if cmd.path == "global up" {
        if !cmd.only(&["no-interactive", "json", "logging", "no-logging"]) {
            return None;
        }
        if cmd.flag("logging") && cmd.flag("no-logging") {
            return Some(output::failure(
                cmd.flag("json"),
                "E_USAGE",
                "Use either --logging or --no-logging, not both.",
            ));
        }
    }
    if restricted {
        if cmd.path == "global up" {
            let signals = QuitSignals::listen().ok()?;
            return Some(up::slim(cmd, &signals.status));
        }
        return Some(slim(&cmd.path));
    }
    let home = settings::absolute(&settings::home()?)?;
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let run = || {
        #[cfg(target_os = "linux")]
        if cmd.path == "global trust" && cmd.only(&["no-interactive"]) {
            return Some(admin::configure(
                &home,
                crate::prompt::available(cmd)?,
                signal,
            ));
        }
        if cmd.path == "global install" {
            return up::install::start(cmd, home, exe, signal);
        }
        if cmd.path == "global cert" {
            return cert::generate(cmd, &home, signal);
        }
        if cmd.path == "global up" {
            let docker = Program::on_path("docker")?.to_str()?.to_owned();
            return up::start(
                cmd,
                Stack {
                    home,
                    docker,
                    context: None,
                },
                signal,
            );
        }
        if cmd.path == "global status" && cmd.only(&["json", "no-interactive"]) {
            return observe::status::run(cmd, home, status_hint(native), signal);
        }
        let mutating = matches!(cmd.path.as_str(), "global down" | "global logs-reset")
            && cmd.only(&["no-interactive"]);
        let interactive = if mutating {
            crate::prompt::available(cmd)?
        } else {
            false
        };
        let logs = match cmd.path.as_str() {
            "global down" if mutating => {
                stop::supports_down(&home, interactive)?;
                None
            }
            "global logs-reset" if mutating => None,
            "global logs" => Some(logs::Options::parse(cmd)?),
            "global ca" if cmd.only(&["print", "no-interactive"]) => None,
            _ => return None,
        };
        let docker = Program::on_path("docker")?;
        let docker = docker.to_str()?.to_owned();
        let stack = Stack {
            home,
            docker,
            context: None,
        };
        // The compatibility owner still handles interactive backend startup.
        // No switch of owners is permitted after selecting a live client.
        probe(stack.command().arg("info"), signal)?;
        if let Some(exit) = interrupted_exit(signal) {
            return Some(Ok(exit));
        }
        Some(match cmd.path.as_str() {
            "global down" => stop::down(&stack, signal),
            "global logs-reset" => stop::reset(&stack, interactive, signal),
            "global logs" => logs?.run(&stack, signal),
            _ => cert::export(&stack, cmd.flag("print"), signal),
        })
    };
    let result = run();
    interrupted_exit(signal).map(Ok).or(result)
}
/// A previous TypeScript startup writes this empty file even for a home
/// that has never used the remote bridge. Do not create it in new homes.
fn local(home: &Path) -> bool {
    const EMPTY: &str =
        "name: hack-remote-routes\nservices: {}\nnetworks:\n  hack-dev:\n    external: true\n";
    if inputs::absent(&home.join("caddy")) {
        return true;
    }
    inputs::absent(&home.join("caddy/remote-routes.json"))
        && inputs::document(&home.join("caddy/docker-compose.remote-routes.yml"))
            .is_some_and(|value| value.as_deref().is_none_or(|s| s == EMPTY))
}
