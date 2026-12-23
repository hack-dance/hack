//! Use the launch endpoint for both the initial client and cleanup.
//! A client exit code alone cannot prove that the guest has stopped.
use super::{
    admission::token,
    direct::{self, Confirmation},
};
use crate::{cli::Invocation, host::Program, process::Task, settings};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::AtomicUsize,
    time::Duration,
};

type Env = BTreeMap<String, String>;
#[derive(Serialize, Deserialize)]
struct Target {
    #[serde(skip_serializing_if = "Option::is_none")]
    config: Option<PathBuf>,
    context: String,
}
#[derive(Deserialize)]
struct DockerConfig {
    #[serde(rename = "currentContext")]
    context: Option<String>,
}
impl Target {
    fn read(cwd: &Path, env: &Env) -> Self {
        let var = |k: &str| env.get(k).filter(|v| !v.is_empty());
        let config = var("DOCKER_CONFIG").map(|v| cwd.join(v));
        let saved = || {
            let dir = config
                .clone()
                .or_else(|| Some(PathBuf::from(var("HOME")?).join(".docker")))?;
            let file = settings::read_regular(&dir.join("config.json"), 4 * 1024 * 1024).ok()?;
            serde_json::from_slice::<DockerConfig>(&file)
                .ok()?
                .context
                .filter(|v| !v.is_empty())
        };
        let context = if var("DOCKER_HOST").is_some() {
            "default".into()
        } else {
            var("DOCKER_CONTEXT")
                .cloned()
                .or_else(saved)
                .unwrap_or_else(|| "default".into())
        };
        Self { config, context }
    }
    fn apply(&self, command: &mut Command) {
        command.env("DOCKER_CONTEXT", &self.context);
        if let Some(path) = &self.config {
            command.env("DOCKER_CONFIG", path);
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Container {
    name: String,
    service: String,
}
#[derive(Serialize, Deserialize)]
struct Guest {
    marker: String,
    service: String,
    compose: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Direct {
    origin: PathBuf,
    receipt: String,
}

pub(super) enum Route {
    Compose(Vec<String>),
    Direct { origin: PathBuf, receipt: String },
}

pub(super) struct Child {
    pub command: Command,
    pub stdin: Stdio,
    pub confirmation: Option<Confirmation>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Launch {
    argv: Vec<String>,
    pub cwd: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    container: Option<Container>,
    #[serde(skip_serializing_if = "Option::is_none")]
    guest: Option<Guest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    docker: Option<Target>,
    #[serde(skip_serializing_if = "Option::is_none")]
    direct: Option<Direct>,
}

impl Launch {
    pub fn new(
        cmd: &Invocation,
        cwd: PathBuf,
        route: Route,
        service: &str,
        env: &Env,
        skip: bool,
    ) -> io::Result<Self> {
        let mut argv = match route {
            Route::Compose(argv) => argv,
            Route::Direct { origin, receipt } => {
                return Ok(Self {
                    argv: direct::arguments(cmd).ok_or(io::ErrorKind::InvalidInput)?,
                    cwd,
                    container: None,
                    guest: None,
                    docker: None,
                    direct: Some(Direct { origin, receipt }),
                });
            }
        };
        let mut guest = None;
        let mut container = None;
        let token = token::<20>()?;
        if cmd.path == "run" {
            let name = format!("hack-bg-{token}");
            argv.extend(["run", "--rm", "-T", "--name", &name].map(String::from));
            if skip {
                argv.push("--no-deps".into())
            }
            container = Some(Container {
                name,
                service: service.into(),
            })
        } else {
            guest = Some(Guest {
                marker: token.clone(),
                service: service.into(),
                compose: argv.clone(),
            });
            argv.extend(["exec", "-T", "-e"].map(String::from));
            argv.push(format!("HACK_BACKGROUND_COMMAND={token}"));
        }
        if let Some(workdir) = cmd
            .value("workdir")
            .map(settings::trim)
            .filter(|s| !s.is_empty())
        {
            argv.extend(["-w", workdir].map(String::from));
        }
        argv.push(service.into());
        argv.extend(cmd.values("@cmd").map(String::from));
        let docker = Target::read(&cwd, env);
        Ok(Self {
            argv,
            cwd,
            container,
            guest,
            docker: Some(docker),
            direct: None,
        })
    }

    fn docker(&self, env: &Env, args: &[String]) -> Option<Command> {
        let mut command = Command::new("docker");
        command
            .current_dir(&self.cwd)
            .args(args)
            .env_clear()
            .envs(env);
        self.docker.as_ref()?.apply(&mut command);
        Program::isolated(&command)
    }
    pub fn child(&self, env: &Env, backend: &str) -> Option<Child> {
        if let Some(direct) = &self.direct {
            if backend != "native"
                || !direct.origin.is_absolute()
                || self.docker.is_some()
                || self.container.is_some()
                || self.guest.is_some()
            {
                return None;
            }
            let (stdin, confirmation) = Confirmation::prepare(&direct.receipt).ok()?;
            let mut command = Command::new(std::env::current_exe().ok()?.canonicalize().ok()?);
            command
                .current_dir(&direct.origin)
                .env_clear()
                .envs(env)
                .env("HACK_NO_INTERACTIVE", "1")
                .arg(direct::ARG)
                .args(&self.argv);
            return Some(Child {
                command,
                stdin,
                confirmation: Some(confirmation),
            });
        }
        if backend != "compose" {
            return None;
        }
        if self.argv.first()?.as_str() != "docker" || self.argv.get(1)?.as_str() != "compose" {
            return None;
        }
        Some(Child {
            command: self.docker(env, &self.argv[1..])?,
            stdin: Stdio::null(),
            confirmation: None,
        })
    }
    fn probe(&self, env: &Env, args: &[String], seconds: u64) -> Option<Output> {
        let mut cmd = self.docker(env, args)?;
        Task::capture_bounded(
            &mut cmd,
            &[],
            &AtomicUsize::new(0),
            Duration::from_secs(seconds),
            65536,
            65536,
        )
        .ok()
    }
    pub fn stop(&self, env: &Env) -> &'static str {
        let stopped = if let Some(guest) = &self.guest {
            let mut args = guest.compose[1..].to_vec();
            args.extend(
                [
                    "exec",
                    "-T",
                    "-e",
                    "HACK_BACKGROUND_STOP_PROBE=1",
                    &guest.service,
                    "sh",
                    "-c",
                    STOP_GUEST,
                    "hack-background-stop",
                    &guest.marker,
                ]
                .map(String::from),
            );
            self.probe(env, &args, 10)
                .is_some_and(|result| result.status.success())
        } else if let Some(container) = &self.container {
            self.remove(env, container) == Some(true)
        } else {
            false
        };
        if stopped { "stopped" } else { "not_confirmed" }
    }
    fn remove(&self, env: &Env, c: &Container) -> Option<bool> {
        let missing = |out: &Output| {
            let error = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
            !out.status.success()
                && (error.contains("no such object") || error.contains("no such container"))
        };
        let inspect = |format: &str| {
            self.probe(
                env,
                &[
                    "inspect",
                    "--type",
                    "container",
                    "--format",
                    format,
                    &c.name,
                ]
                .map(String::from),
                5,
            )
        };
        // A replacement claiming the same name between inspect and rm
        // survives. The immutable ID is the only removal target.
        let before = inspect(
            r#"{{.Id}} {{index .Config.Labels "com.docker.compose.oneoff"}} {{index .Config.Labels "com.docker.compose.service"}}"#,
        )?;
        if !before.status.success() {
            return Some(missing(&before));
        }
        let value = std::str::from_utf8(&before.stdout).ok()?.trim();
        let (id, labels) = value.split_once(' ')?;
        if id.len() != 64
            || !id.bytes().all(|b| b.is_ascii_hexdigit())
            || labels != format!("True {}", c.service)
        {
            return None;
        }
        self.probe(env, &["rm", "--force", id].map(String::from), 10)?;
        Some(missing(&inspect("{{.Id}}")?))
    }
}

// Runs in the selected Linux container. Check procfs access and revalidate
// the anonymous command marker before every signal.
const STOP_GUEST: &str = r##"m="HACK_BACKGROUND_COMMAND=$1"
nl="
"
has() { e=$(tr '\0' '\n' 2>/dev/null < "$1/environ") || return 1; case "$nl$e$nl" in *"$nl$2$nl"*) return 0 ;; esac; return 1; }
has "/proc/$$" "HACK_BACKGROUND_STOP_PROBE=1" || exit 3
marked() { for d in /proc/[0-9]*; do has "$d" "$m" && echo "${d##*/}"; done; }
first=$(marked)
test -z "$first" && exit 0
for p in $first; do has "/proc/$p" "$m" && kill -TERM "$p" 2>/dev/null; done
sleep 2
for p in $(marked); do has "/proc/$p" "$m" && kill -KILL "$p" 2>/dev/null; done
sleep 1
test -z "$(marked)""##;
