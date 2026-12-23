//! A plan describes the same installation that would run on this host.
//! Only status, network and resolver reads are allowed while building it.
use super::*;
use serde_json::{Value, json};
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(super) use linux::{installation::bootstrap as install_dns, trust::configure};

mod macos;

fn docker(args: &[&str], signal: &AtomicUsize) -> Option<(i32, Vec<u8>)> {
    let mut command = process::tool(Program::on_path("docker")?.to_str()?);
    let out = Task::capture_bounded(
        command.args(args),
        &[],
        signal,
        Duration::from_secs(3),
        1024 * 1024,
        65536,
    )
    .ok()?;
    Some((out.status.code()?, out.stdout))
}

fn installation(plan: &mut Plan, signal: &AtomicUsize) -> bool {
    plan.user(
        "dependencies",
        "Ensure bundled optional tools; on macOS offer Homebrew chafa and mkcert",
        "after custom-domain ownership preflight",
    );
    match docker(&["info"], signal).map(|r| r.0) {
        None | Some(124 | 127) => plan.block(
            "Docker startup",
            "Docker reachability could not be determined",
            "A readable Docker status and detected startup backend, then plan again",
        ),
        Some(0) => (),
        Some(_)
            if cfg!(target_os = "macos")
                && ["/Applications/Docker.app", "/Applications/OrbStack.app"]
                    .iter()
                    .any(|path| Path::new(path).exists()) =>
        {
            plan.user("docker-start", "Start the detected desktop Docker backend", "after optional dependencies and confirmation to start Docker; non-interactive runs accept the default");
        }
        Some(_) if cfg!(target_os = "linux") && Program::on_path("systemctl").is_some() => {
            plan.steps.push(root("docker-start","Start the Docker system service",
            ["sudo","systemctl","start","docker"].map(str::to_owned).to_vec(),
            "after optional dependencies and confirmation to start Docker; non-interactive runs accept the default"));
        }
        Some(_) => {
            plan.refuse("Docker does not seem to be running and no Docker backend was detected. | Install or start Docker, then rerun hack global install");
            return false;
        }
    }
    plan.user(
        "networks",
        "Ensure shared ingress and logging networks",
        "after Docker is ready",
    );
    plan.user("global-files","Materialize global Compose files and schemas; replace the proxy Compose file rendered from settings (backing up a hand-edited copy), offer one batched update with .bak-<UTC> backups for files matching older Hack renderings, and prompt individually for hand-edited files","after network setup");
    plan.user(
        "global-stack",
        "Start Caddy, the opt-in logging stack when it is on, and the optional user daemon",
        "after global files are ready; no administrator rights for this step",
    );
    true
}

fn shell(args: &[String]) -> String {
    args.iter()
        .map(|s| {
            if !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./~-".contains(&b))
            {
                s.clone()
            } else {
                format!("'{}'", s.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn root(id: &str, description: &str, argv: Vec<String>, when: &str) -> Value {
    json!({"privilege":"root","id":id,"description":description,
        "shell":shell(&argv),"argv":argv,"when":when})
}

struct Plan {
    command: &'static str,
    refused: Option<String>,
    blocked: Vec<Value>,
    steps: Vec<Value>,
}
impl Plan {
    fn new(command: &'static str) -> Self {
        Self {
            command,
            refused: None,
            blocked: Vec::new(),
            steps: Vec::new(),
        }
    }
    fn refuse(&mut self, why: &str) {
        self.refused = Some(why.to_owned());
        self.steps.clear();
        self.blocked.clear();
    }
    fn block(&mut self, phase: &str, reason: &str, prerequisite: &str) {
        self.blocked
            .push(json!({ "phase":phase,"reason":reason,"prerequisite":prerequisite }));
    }
    fn user(&mut self, id: &str, description: &str, when: &str) {
        self.steps
            .push(json!({"privilege":"user","id":id,"description":description,"when":when}));
    }
    fn render(mut self) -> Value {
        for (i, step) in self.steps.iter_mut().enumerate() {
            step["order"] = json!(i + 1);
        }
        json!({"schema":"hack.global-admin-plan.v1","command":self.command,
          "platform":if cfg!(target_os="macos"){"darwin"}else{std::env::consts::OS},
          "refused":self.refused,"complete":self.refused.is_none()&&self.blocked.is_empty(),
          "steps":self.steps,"blocked":self.blocked})
    }
    fn emit(self) -> io::Result<ExitCode> {
        let doc = self.render();
        if let Some(message) = doc["refused"].as_str() {
            return output::with_detail(true, "E_PLAN_REFUSED", message, json!({"plan":doc}));
        }
        if doc["complete"] != true {
            output::with_detail(
                true,
                "E_PLAN_INCOMPLETE",
                "Administrator plan is incomplete; inspect error.detail.plan.blocked before proceeding.",
                json!({"plan":doc}),
            )?;
            return Ok(ExitCode::from(3));
        }
        output::result(doc)?;
        Ok(ExitCode::SUCCESS)
    }
}

pub(super) fn run(cmd: &Invocation, native: bool, slim: bool) -> Option<io::Result<ExitCode>> {
    let trust = cmd.path == "global trust";
    let action = if trust { "trust" } else { "install" };
    if !cmd.flag("plan") {
        let message = format!("Use --json with --plan: hack global {action} --plan --json");
        return Some(output::failure(true, "E_USAGE", &message).map(|_| ExitCode::from(2)));
    }
    if !cmd.flag("json") {
        output::diagnostic("ERROR: --plan prints JSON only: add --json");
        return Some(Ok(ExitCode::from(2)));
    }
    let mut plan = Plan::new(action);
    if native {
        plan.refuse(if trust{
            "Native trust needs an exact reviewed HTTPS origin; hack global trust refuses on the native runtime"
        }else{
            "Native global DNS/TLS installation needs a scoped host-domain plan; hack global install refuses on the native runtime"
        });
    } else if slim {
        plan.refuse(&format!("hack global {action} is unavailable in slim mode"));
    } else {
        let signals = QuitSignals::listen().ok()?;
        if cfg!(target_os = "macos") {
            if trust {
                macos::trust(&mut plan, cmd, &signals.status, false)?;
            } else {
                macos::install::preview(&mut plan, cmd, &signals.status)?;
            }
        } else {
            #[cfg(target_os = "linux")]
            if trust {
                linux::trust::plan(&mut plan, &signals.status)?;
            } else {
                linux::install(&mut plan, &signals.status);
            }
            #[cfg(not(target_os = "linux"))]
            return None;
        }
        if let Some(exit) = interrupted_exit(&signals.status) {
            return Some(Ok(exit));
        }
    }
    Some(plan.emit())
}
