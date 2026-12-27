//! Run one global startup under the shared proxy lock. Once the first
//! setting or generation is written, all failures stay with this owner.
mod bind;
pub(super) mod install;
mod logging;
mod ready;
mod routes;

use super::{Stack, change, inherited, local, observe};
use crate::{
    cli::Invocation,
    compose::ingress,
    inputs::{self, Prior},
    output,
    process::{self, Task, interrupted_exit},
    saved::Directory,
    settings,
};
use ready::Service;
use serde_json::{Value, json};
use std::{
    io,
    os::fd::AsFd,
    path::PathBuf,
    process::{Command, ExitCode, Stdio},
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

struct Problem {
    code: &'static str,
    message: String,
    exit: u8,
}

impl Problem {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            exit: 1,
        }
    }
    fn failed(message: &str) -> Self {
        Self::new("E_GLOBAL_INFRA_DOWN", message)
    }
    fn child(exit: u8, message: &str) -> Self {
        Self {
            exit,
            ..Self::failed(message)
        }
    }
    fn changed() -> Self {
        Self::failed("The global stack changed during startup. Inspect it before retrying.")
    }
}

struct Plan {
    proxy: Prior,
    logging: logging::Choice,
    config: PathBuf,
    original: Prior,
    daemon: bool,
}

impl Plan {
    fn read(stack: &Stack, cmd: &Invocation, signal: &AtomicUsize) -> Option<Self> {
        // Login checks image provenance and may republish private mounts.
        // Host DNS recovery on Mac has its own privileged owner.
        if settings::var("HACK_AUTOSTART_LOGIN")? == "1" || !local(&stack.home) {
            return None;
        }
        let config = settings::absolute(&settings::config_path()?)?;
        let original = Prior::read(&config)?;
        let doc = match original.text.as_deref() {
            Some(text) => serde_json::from_str::<Value>(text).ok()?,
            None => json!({}),
        };
        let daemon = match doc.pointer("/controlPlane/daemon/autoStart") {
            None => true,
            Some(v) => v.as_bool()?,
        };
        let proxy = Prior::read(&stack.home.join("caddy/docker-compose.yml"))?;
        let logging = logging::Choice::read(cmd, stack, &doc, proxy.text.is_some())?;
        if let Some(file) = &proxy.text
            && conflict(stack, signal, file)
        {
            return None;
        }
        Some(Self {
            proxy,
            logging,
            config,
            original,
            daemon,
        })
    }
}

fn conflict(stack: &Stack, signal: &AtomicUsize, source: &str) -> bool {
    let reserved = ["172.30.0.2", "172.30.0.53"]
        .into_iter()
        .filter(|ip| source.contains(&format!("ipv4_address: {ip}")))
        .collect::<Vec<_>>();
    if reserved.is_empty() {
        return false;
    }
    let Some(network) = Task::inspect(
        stack.command().args(["network", "inspect", "hack-dev"]),
        signal,
        Duration::from_secs(5),
    )
    .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok()) else {
        return false;
    };
    network
        .pointer("/0/Containers")
        .and_then(Value::as_object)
        .is_some_and(|v| {
            v.values().any(|container| {
                let name = container["Name"].as_str().unwrap_or_default();
                let ip = container["IPv4Address"]
                    .as_str()
                    .unwrap_or_default()
                    .split('/')
                    .next()
                    .unwrap_or_default();
                !name.starts_with("hack-dev-proxy-") && reserved.contains(&ip)
            })
        })
}

struct Runner<'a> {
    stack: &'a Stack,
    signal: &'a AtomicUsize,
    plan: &'a Plan,
    machine: bool,
    valid: &'a dyn Fn() -> bool,
}

impl Runner<'_> {
    fn check(&self) -> Result<(), Problem> {
        if (self.valid)()
            && local(&self.stack.home)
            && Prior::read(&self.stack.home.join("caddy/docker-compose.yml")).as_ref()
                == Some(&self.plan.proxy)
            && self.plan.logging.current(self.stack)
        {
            Ok(())
        } else {
            Err(Problem::changed())
        }
    }

    fn pause(&self, delay: Duration) -> Result<(), Problem> {
        let end = Instant::now() + delay;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            if interrupted_exit(self.signal).is_some() {
                return Err(Problem::changed());
            }
            std::thread::sleep(left.min(Duration::from_millis(25)));
        }
        self.check()
    }

    fn read(&self, cmd: &mut Command) -> Option<Vec<u8>> {
        Task::inspect(cmd, self.signal, Duration::from_secs(5))
    }

    fn log(&self, level: &str, message: &str) {
        if self.machine || matches!(level, "ERROR" | "WARN") {
            output::diagnostic(&format!("{level}: {message}"));
        } else {
            let _ = output::text(message);
        }
    }

    fn run(&self, cmd: &mut Command) -> Result<u8, Problem> {
        self.check()?;
        if self.machine {
            let fd = io::stderr()
                .as_fd()
                .try_clone_to_owned()
                .map_err(|_| Problem::failed("Cannot redirect startup progress."))?;
            cmd.stdout(Stdio::from(fd));
        }
        inherited(cmd, self.signal)
            .map_err(|_| Problem::failed("Cannot run the selected startup command."))
    }

    fn daemon(&self) -> Result<(), Problem> {
        if settings::var("HACK_DAEMON_AUTOSTART_DISABLE").is_some_and(|s| s.trim() == "1") {
            self.log("INFO","Skipping hackd start: hackd autostart is disabled by HACK_DAEMON_AUTOSTART_DISABLE=1.");
        } else if settings::var("HACK_CANDIDATE_ENTRYPOINT").is_none_or(|s| !s.is_empty()) {
            self.log(
                "INFO",
                "Skipping hackd start: hackd autostart is disabled for a candidate run.",
            );
        } else if self.plan.daemon {
            self.log("STEP", "Ensuring hackd is running…");
            let exe = std::env::current_exe()
                .map_err(|_| Problem::failed("Cannot find the current executable."))?;
            let mut command = Command::new(exe);
            command.args(["daemon", "start"]).stdin(Stdio::null());
            for key in process::KEY_MATERIAL {
                command.env_remove(key);
            }
            if self.run(&mut command)? != 0 {
                self.log("WARN", "Unable to start hackd (continuing)")
            }
        }
        Ok(())
    }

    fn start(&self, service: Service) -> Result<(), Problem> {
        self.log(
            "STEP",
            match service {
                Service::Proxy => "Starting Caddy…",
                Service::Logging => "Starting logging stack…",
            },
        );
        let status =
            self.run(
                self.stack
                    .compose(service.dir())
                    .args(["up", "-d", "--remove-orphans"]),
            )?;
        if status != 0 {
            return Err(match service {
                Service::Proxy => self.refused_proxy(status),
                Service::Logging => Problem::child(status, "hack global up failed"),
            });
        }
        Ok(())
    }

    fn routing(&self) -> Result<Value, Problem> {
        self.check()?;
        if self
            .read(self.stack.command().args(["compose", "version", "--short"]))
            .is_none()
        {
            return Err(Problem::new(
                "E_DOCKER_UNAVAILABLE",
                crate::compose::NO_COMPOSE,
            ));
        }
        let Some(source) = self.plan.proxy.text.as_deref() else {
            let path = self.stack.home.join("caddy/docker-compose.yml");
            let message = format!("Missing {}. Run: hack global install", path.display());
            self.log("ERROR", &message);
            return Err(Problem::failed(&message));
        };
        let defects = || observe::proxy_issues(self.stack, self.signal, source).unwrap_or_default();
        let issues = defects();
        if !issues.is_empty() {
            self.log("WARN",&format!("Global proxy containers are running without their ingress network:\n{}\nRecreating the proxy stack…",issues.join("\n")));
            let status = self.run(self.stack.compose("caddy").arg("down"))?;
            if status != 0 {
                return Err(Problem::child(status, "hack global up failed"));
            }
        }
        if conflict(self.stack, self.signal, source) {
            return Err(Problem::failed(
                "Reserved ingress IPs are currently occupied on hack-dev. Retry global startup.",
            ));
        }
        self.daemon()?;
        self.start(Service::Proxy)?;
        let issues = defects();
        if !issues.is_empty() {
            let message = format!(
                "Global proxy is still not on its ingress network after startup:\n{}\nFix: hack global down && hack global up, then hack doctor",
                issues.join("\n")
            );
            self.log("ERROR", &message);
            return Err(Problem::failed(&message));
        }
        self.wait(Service::Proxy)?;
        self.routes(source)
    }
}

fn finish(machine: bool, result: Result<(), Problem>, data: Value) -> io::Result<ExitCode> {
    match result {
        Ok(()) => {
            if machine {
                output::result(data)?
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(problem) => {
            output::with_detail(machine, problem.code, &problem.message, data)?;
            Ok(ExitCode::from(problem.exit))
        }
    }
}

fn initial() -> Value {
    json!({"schema":"hack.global-up.v1","failedStage":"routing","logging":null,"routes":null})
}

pub(super) fn slim(cmd: &Invocation, signal: &AtomicUsize) -> io::Result<ExitCode> {
    if cmd.flag("logging") || cmd.flag("no-logging") {
        let enabled = cmd.flag("logging");
        if settings::config_path()
            .and_then(|path| crate::config::save_logging(&path, enabled, signal, || Some(())))
            .is_none()
        {
            output::diagnostic("WARN: The global logging setting could not be saved.");
        }
    }
    let exit = super::slim(&cmd.path)?;
    if cmd.flag("json") {
        return finish(
            true,
            Err(Problem::failed("hack global up failed")),
            initial(),
        );
    }
    Ok(exit)
}

fn execute(
    stack: &Stack,
    machine: bool,
    signal: &AtomicUsize,
    mut plan: Plan,
) -> io::Result<ExitCode> {
    let root = stack.home.join("caddy");
    let state = || Prior::read(&plan.config).as_ref() == Some(&plan.original);
    if !state() || interrupted_exit(signal).is_some() {
        return Err(io::Error::other("Global settings changed before startup."));
    }
    if inputs::absent(&stack.home) {
        let parent = stack
            .home
            .parent()
            .and_then(|p| Directory::hold(p, false))
            .ok_or_else(|| io::Error::other("Cannot create the selected home."))?;
        parent
            .private_child(
                stack
                    .home
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default(),
            )
            .ok_or_else(|| io::Error::other("Cannot create the selected home."))?;
    }
    Directory::hold(&stack.home, false)
        .ok_or_else(|| io::Error::other("Cannot open the selected home."))?
        .ensure_child(c"caddy")?;
    let mut data = initial();
    let result = change::run(&root, signal, |valid| {
        let save = Runner {
            stack,
            signal,
            plan: &plan,
            machine,
            valid,
        };
        let config = match save.save_logging() {
            Ok(prior) => prior,
            Err(e) => return Ok(Err(e)),
        };
        let settings = || {
            valid()
                && Prior::read(&plan.config).as_ref() == Some(&config)
                && Prior::read(&stack.home.join("caddy/docker-compose.yml")).as_ref()
                    == Some(&plan.proxy)
        };
        let written = match plan.logging.materialize(stack, signal, &settings) {
            Ok(files) => files,
            Err(e) => return Ok(Err(e)),
        };
        let current = || settings() && written.as_ref().is_none_or(|files| files.current());
        let runner = Runner {
            stack,
            signal,
            plan: &plan,
            machine,
            valid: &current,
        };
        data["routes"] = match runner.routing() {
            Ok(routes) => routes,
            Err(problem) => return Ok(Err(problem)),
        };
        if let Some(e) = routes::failure(&data["routes"]) {
            return Ok(Err(e));
        }
        data["failedStage"] = json!("logging");
        data["logging"] = json!({"enabled":plan.logging.enabled});
        if let Err(e) = runner.logging() {
            return Ok(Err(e));
        }
        if let Err(e) = runner.check() {
            return Ok(Err(e));
        }
        data["failedStage"] = Value::Null;
        Ok(Ok(()))
    })?;
    if let Some(code) = interrupted_exit(signal) {
        return Ok(code);
    }
    if !matches!(data["failedStage"].as_str(), Some("routing"))
        && let Some(mut cache) = ingress::Stack::prepare()
    {
        let _ = cache.inspect(signal, || Some(()));
    }
    if result.is_ok() {
        if machine {
            output::diagnostic("SUCCESS: Global infra is up")
        } else {
            output::text("Global infra is up")?;
        }
    }
    finish(machine, result, data)
}

pub(super) fn start(
    cmd: &Invocation,
    mut stack: Stack,
    signal: &AtomicUsize,
) -> Option<io::Result<ExitCode>> {
    let machine = cmd.flag("json");
    dns_ready(signal)?;
    stack.context = local_engine(&stack, signal)?;
    let plan = Plan::read(&stack, cmd, signal)?;
    super::probe(stack.command().arg("info"), signal)?;
    Some(execute(&stack, machine, signal, plan))
}

/// Host DNS recovery belongs to the installation workflow. Check it
/// before taking the writer lease so a transfer cannot repeat startup.
fn dns_ready(signal: &AtomicUsize) -> Option<()> {
    if !cfg!(target_os = "macos") {
        return Some(());
    }
    let Some(path) = super::Program::on_path("brew") else {
        return Some(());
    };
    let brew = |args: &[&str]| {
        Task::capture_bounded(
            process::tool(path.to_str()?).args(args),
            &[],
            signal,
            Duration::from_secs(10),
            1024 * 1024,
            65536,
        )
        .ok()
    };
    if !brew(&["list", "dnsmasq"])?.status.success() {
        return Some(());
    }
    let list = brew(&["services", "list"])?;
    if !list.status.success() {
        return None;
    }
    let mut parts = std::str::from_utf8(&list.stdout)
        .ok()?
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("dnsmasq"))?
        .split_whitespace();
    (parts.nth(1) == Some("started") && parts.next() == Some("root")).then_some(())
}

/// The HTTPS fallback assumes a local engine. Resolve named contexts
/// without reading registry credentials or dumping the context document.
fn local_engine(stack: &Stack, signal: &AtomicUsize) -> Option<Option<String>> {
    let host = settings::var("DOCKER_HOST")?;
    let context = settings::var("DOCKER_CONTEXT")?;
    if context.is_empty() && !host.is_empty() {
        return host.starts_with("unix://").then_some(None);
    }
    let chosen = if context.is_empty() {
        super::probe(stack.command().args(["context", "show"]), signal)?
            .trim()
            .to_owned()
    } else {
        context
    };
    if chosen == "default" {
        return Some(Some(chosen));
    }
    if chosen.is_empty() || chosen.starts_with('-') || chosen.contains(['\r', '\n']) {
        return None;
    }
    let endpoint = super::probe(
        stack.command().args([
            "context",
            "inspect",
            "--format",
            "{{.Endpoints.docker.Host}}",
            &chosen,
        ]),
        signal,
    )?;
    endpoint
        .trim()
        .starts_with("unix://")
        .then_some(Some(chosen))
}
