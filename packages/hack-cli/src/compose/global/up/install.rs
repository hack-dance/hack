//! Bootstrap the local Compose stack. Resolve command ownership before
//! creating a network or writing a document. Installation and startup hold
//! the same proxy change lock, including route checks.
pub(super) mod assets;
pub(in crate::compose::global) mod networks;
mod without_docker;
use super::super::Program;
use super::*;
use assets::Files;

pub(in crate::compose::global) fn start(
    cmd: &Invocation,
    home: PathBuf,
    exe: &std::path::Path,
    signal: &AtomicUsize,
) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["no-interactive", "install-brew-deps"]) {
        return None;
    }
    let Some(docker) = Program::on_path("docker") else {
        let tools = without_docker::Tools::read(cmd, signal)?;
        let launcher = crate::launcher::display_name(exe)?;
        return Some(tools.without_docker(&home, &launcher));
    };
    if !cfg!(target_os = "linux") || settings::var("HACK_AUTOSTART_LOGIN")? == "1" {
        return None;
    }
    let mut stack = Stack {
        home,
        context: None,
        docker: docker.to_str()?.to_owned(),
    };
    let files = Files::read(&stack.home)?;
    let tools = without_docker::Tools::read(cmd, signal)?;
    stack.context = local_engine(&stack, signal)?;
    // An unavailable engine may still need the interactive startup owner.
    // Complete that read-only probe before taking responsibility for tools.
    let engine = super::super::probe(stack.command().arg("info"), signal);
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    engine?;
    Some(execute_install(cmd, &stack, signal, files, tools))
}

fn execute_install(
    cmd: &Invocation,
    stack: &Stack,
    signal: &AtomicUsize,
    mut files: Files,
    tools: without_docker::Tools<'_>,
) -> io::Result<ExitCode> {
    if !files.current() || interrupted_exit(signal).is_some() {
        return finish(false, Err(Problem::changed()), initial());
    }
    // Provisioning can create bin/ and libexec/. Bind the home first, but
    // leave the proxy untouched until the session setting is accepted.
    files.ensure_home(signal)?;
    let code = tools.install(&stack.home)?;
    if code != ExitCode::SUCCESS {
        return Ok(code);
    }
    let compose = super::super::probe(
        stack.command().args(["compose", "version", "--short"]),
        signal,
    );
    if let Some(code) = interrupted_exit(signal) {
        return Ok(code);
    }
    if compose.is_none() {
        return output::failure(false, "E_DOCKER_UNAVAILABLE", crate::compose::NO_COMPOSE);
    }
    files.ensure(signal)?;
    let mut data = initial();
    let result = change::run(&stack.home.join("caddy"), signal, |held| {
        Ok(prepare(
            cmd,
            stack,
            signal,
            &mut files,
            held,
            &mut data,
            tools.interactive,
        ))
    })?;
    if let Some(code) = interrupted_exit(signal) {
        return Ok(code);
    }
    if result.is_ok() {
        if let Some(mut cache) = ingress::Stack::prepare() {
            let _ = cache.inspect(signal, || Some(()));
        }
        files.record(signal)?;
        output::text("Global install\nNext:")?;
        if files.templates.logging {
            output::text("- Open https://logs.hack.local")?;
        } else {
            output::text("- Logs: hack logs (for Loki and Grafana: hack global up --logging)")?;
        }
        output::text("- Start a repo with: hack init && hack up")?;
    } else {
        output::diagnostic(
            "Global install did not finish. Inspect the global stack and rerun: hack global install",
        );
    }
    finish(false, result, data)
}

fn prepare(
    cmd: &Invocation,
    stack: &Stack,
    signal: &AtomicUsize,
    files: &mut Files,
    held: &dyn Fn() -> bool,
    data: &mut Value,
    interactive: bool,
) -> Result<(), Problem> {
    let fixed = networks::ensure(stack, signal, &|| held() && files.current())?;
    if !fixed {
        output::diagnostic(
            "WARN: hack-dev network has no subnet; CoreDNS will resolve via dynamic IP.",
        );
    }
    let fast = networks::fast(stack, signal);
    files
        .write(fixed, fast, held)
        .map_err(|_| Problem::changed())?;
    output::diagnostic("Global files ready in ~/.hack/");
    let plan = Plan::read(stack, cmd, signal).ok_or_else(Problem::changed)?;
    let prior = Runner {
        stack,
        signal,
        plan: &plan,
        machine: false,
        valid: &|| held() && files.current(),
    }
    .save_logging()?;
    files.saved(&plan.config, prior)?;
    let valid = || held() && files.current();
    let runner = Runner {
        stack,
        signal,
        plan: &plan,
        machine: false,
        valid: &valid,
    };
    runner.check()?;
    data["routes"] = runner.routing()?;
    if let Some(problem) = routes::failure(&data["routes"]) {
        return Err(problem);
    }
    data["failedStage"] = json!("logging");
    data["logging"] = json!({"enabled":plan.logging.enabled});
    let logging = runner.logging();
    runner.check()?;
    let configured = if fixed {
        let report = observe::installation_dns(signal);
        if let Some(message) = report["message"].as_str() {
            output::diagnostic(message);
        }
        if let Some(steps) = report["fix"].as_array() {
            for s in steps.iter().filter_map(Value::as_str) {
                output::diagnostic(s);
            }
        }
        #[cfg(target_os = "linux")]
        {
            super::super::admin::install_dns(&report, interactive, signal, &|| {
                valid()
                    && Task::inspect(
                        stack.command().args(["network", "inspect", "hack-dev"]),
                        signal,
                        Duration::from_secs(5),
                    )
                    .is_some_and(|data| networks::subnet(&data))
            })
            .map_err(|e| {
                output::diagnostic("Linux DNS result: failed");
                Problem::failed(e)
            })?
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = interactive;
            report["state"] == "configured"
        }
    } else {
        false
    };
    if configured {
        output::diagnostic("Linux DNS result: configured");
    } else {
        output::diagnostic(
            "Linux DNS result: skipped\nHost DNS was not configured in this run; verifying proxy routes without host-DNS lookup.",
        );
    }
    logging?;
    runner.check()?;
    data["failedStage"] = Value::Null;
    Ok(())
}
