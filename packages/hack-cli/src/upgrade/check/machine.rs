//! Host checks only observe. They never start an engine, activate a
//! candidate, install a service or change routing to improve a diagnosis.
mod candidate;
mod proxy;
use super::{Context, Finding, Status, store};
use crate::{
    cli::VERSION,
    daemon,
    host::Program,
    installation::{self, Install},
    process::{self, Task},
    settings,
};
use std::{path::Path, sync::atomic::AtomicUsize, thread, time::Duration};

fn output(file: &Path, argv: &[&str], signal: &AtomicUsize) -> Option<String> {
    let bytes = Task::capture_bounded(
        process::tool(file.to_str()?).args(argv),
        &[],
        signal,
        Duration::from_secs(5),
        512 * 1024,
        64 * 1024,
    )
    .ok()?;
    bytes
        .status
        .success()
        .then(|| String::from_utf8_lossy(&bytes.stdout).into_owned())
}

fn installed(ctx: &Context<'_>) -> Vec<Finding> {
    let (kind, summary) = match Program::on_path("hack") {
        None => (
            Install::Missing,
            format!("Running {VERSION}; no hack is on PATH."),
        ),
        Some(path) => {
            let kind = installation::detect(&path);
            let text = output(&path, &["--version"], ctx.signal);
            let version = text
                .as_deref()
                .and_then(|v| v.split_whitespace().next_back())
                .unwrap_or("an unknown version");
            (
                kind,
                format!(
                    "Running {VERSION}; the hack on PATH is {version} ({}) at {}.",
                    kind.name(),
                    path.display()
                ),
            )
        }
    };
    let mut out = vec![Finding::new("installed", Status::Info, summary)];
    if settings::var("HACK_CANDIDATE_ENTRYPOINT").is_some_and(|v| v.trim().is_empty()) {
        let problems = installation::companions(ctx.exe, ctx.signal);
        out.push(if problems.is_empty(){
            Finding::new("install-companions",Status::Ok,"Companion binaries (hack-config-compiler, hack-lifecycle-supervisor) match this CLI.")
        }else{
            let (repair,auto)=installation::guidance(kind,&problems,"hack");
            let finding=Finding::new("install-companions",Status::Blocker,&repair);
            if auto{finding.args(&["update","--repair"])}else{finding.action(repair)}
        });
    }
    out
}

fn login(signal: &AtomicUsize) -> Finding {
    let Some(audit) = daemon::audit(signal) else {
        return Finding::new(
            "daemon",
            Status::Incomplete,
            "Not checked: the daemon service could not be read.",
        )
        .args(&["daemon", "status"]);
    };
    let manager = audit.manager.unwrap_or_default();
    let description = if audit.manager.is_some() {
        format!("{manager}: {}", audit.summary)
    } else {
        audit.summary
    };
    let owner = if audit.managed {
        format!(", run by {manager}")
    } else {
        String::new()
    };
    let state = if audit.running {
        "is running"
    } else {
        "is not running"
    };
    let installed = if audit.installed {
        "registered"
    } else {
        "not registered"
    };
    let finding = Finding::new(
        "daemon",
        if audit.warn {
            Status::Warn
        } else {
            Status::Info
        },
        format!("hackd {state}{owner}; login service {installed} ({description})."),
    );
    match audit.next {
        Some(step) => match step.strip_prefix("hack ") {
            Some(cmd) => finding.args(&cmd.split(' ').collect::<Vec<_>>()),
            None => finding.action(step),
        },
        None => finding,
    }
}

#[cfg(target_os = "linux")]
fn dns(signal: &AtomicUsize) -> Finding {
    let doc = crate::compose::global::installation_dns(signal);
    let state = doc["state"].as_str().unwrap_or("unknown");
    if state == "configured" {
        return Finding::new(
            "linux-dns",
            Status::Ok,
            "The Linux DNS route for Hack's names is configured.",
        );
    }
    if state == "unknown" {
        return Finding::new(
            "linux-dns",
            Status::Incomplete,
            "Not checked: the Linux DNS route could not be read.",
        )
        .args(&["doctor"]);
    }
    let code = doc["code"]
        .as_str()
        .map(|s| format!(" ({s})"))
        .unwrap_or_default();
    let finding = Finding::new(
        "linux-dns",
        Status::Warn,
        format!("Linux DNS route: {state}{code}."),
    )
    .args(&["global", "install"]);
    if let Some(text) = doc["fix"][0].as_str() {
        finding.action(text)
    } else {
        finding
    }
}

fn infrastructure(signal: &AtomicUsize) -> Option<Vec<Finding>> {
    let mut findings = vec![];
    let docker = Program::on_path("docker");
    let engine = docker
        .as_ref()
        .filter(|p| output(p, &["info", "--format", "{{.ServerVersion}}"], signal).is_some());
    if docker.is_none() {
        findings.push(
            Finding::new(
                "docker",
                Status::Warn,
                "Docker is not installed; the Compose backend needs it.",
            )
            .action("Install Docker Engine (or Docker Desktop on macOS)."),
        )
    } else if engine.is_none() {
        findings.push(
            Finding::new(
                "docker",
                Status::Warn,
                "Docker does not answer; global services and proxy ports were not checked.",
            )
            .action("Start Docker, then rerun the upgrade check."),
        )
    }
    let installed = settings::home()?.join("caddy/docker-compose.yml").exists();
    let running = engine
        .and_then(|p| {
            output(
                p,
                &[
                    "ps",
                    "--filter",
                    "label=com.docker.compose.project=hack-dev-proxy",
                    "--format",
                    "{{.State}}",
                ],
                signal,
            )
        })
        .map(|states| {
            let mut rows = states
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .peekable();
            rows.peek().is_some() && rows.all(|line| line == "running")
        });
    let id = "global-infra";
    findings.push(match (installed,running){
        (false,_)=>Finding::new(id,Status::Warn,"Hack's global proxy and DNS are not installed on this machine.").args(&["global","install"]),
        (_,Some(false))=>Finding::new(id,Status::Warn,"Hack's global proxy and DNS are installed but not running.").args(&["global","up"]),
        (_,Some(true))=>Finding::new(id,Status::Ok,"Hack's global proxy and DNS are installed and running."),
        (_,None) if engine.is_some()=>Finding::new(id,Status::Incomplete,"Not checked: listing Hack's global containers failed or ran out of time, so neither they nor the proxy ports were checked.").args(&["global","status"]),
        (_,None)=>Finding::new(id,Status::Info,"Hack's global proxy is installed; whether it runs was not checked.")
    });
    if let (Some(true), Some(file)) = (running, engine) {
        findings.push(proxy::inspect(file, signal))
    }
    #[cfg(target_os = "linux")]
    findings.push(if installed {
        dns(signal)
    } else {
        Finding::new(
            "linux-dns",
            Status::Info,
            "The Linux DNS route is set up by the global install listed above.",
        )
    });
    Some(findings)
}

pub(super) fn inspect(ctx: &Context<'_>, disabled: bool) -> Option<Vec<Finding>> {
    if disabled {
        return Some(offline(ctx));
    }
    thread::scope(|s| {
        let channel = s.spawn(|| candidate::inspect(ctx));
        let service = s.spawn(|| login(ctx.signal));
        let global = s.spawn(|| infrastructure(ctx.signal));
        let secrets = s.spawn(|| store::inspect(ctx));
        let install = installed(ctx);
        let mut out: Vec<_> = channel.join().ok()?.into_iter().collect();
        out.extend(install);
        out.push(service.join().ok()?);
        out.extend(global.join().ok()??);
        out.push(secrets.join().ok()?);
        Some(out)
    })
}

fn offline(ctx: &Context<'_>) -> Vec<Finding> {
    vec![
        Finding::new("host-probes",Status::Incomplete,
            "Host probes are disabled (HACK_HOST_PROBES_DISABLE=1): Docker, the daemon service, global services, proxy ports and DNS were not checked.")
            .action("Unset HACK_HOST_PROBES_DISABLE, then rerun the upgrade check."),
        Finding::new("installed",Status::Info,format!("Running {VERSION}; the hack on PATH could not be checked.")),
        Finding::new("daemon",Status::Warn,"Not checked: the daemon service could not be read.").args(&["daemon","status"]),
        Finding::new("docker",Status::Warn,"Docker does not answer; global services and proxy ports were not checked.").action("Start Docker, then rerun the upgrade check."),
        Finding::new("global-infra",Status::Warn,"Not checked: Hack's global services could not be read.").args(&["global","install"]),
        Finding::new("linux-dns",Status::Warn,"Not checked: the Linux DNS route could not be read.").args(&["doctor"]),
        store::inspect(ctx),
    ]
}
