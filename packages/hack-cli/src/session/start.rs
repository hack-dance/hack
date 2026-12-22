//! Session creation selects the registered checkout, even if the caller
//! is inside a different project. Reuse does not change an existing pane.
use super::{Mode, Mux, Workspace, config, error, literal, notice, scope::Scope};
use crate::{
    cli::Invocation,
    config::ExecutionEnv,
    project::{Project, registry},
    settings,
};
use std::{
    collections::HashSet, env, io, os::unix::fs::PermissionsExt, path::Path, process::ExitCode,
};

const UNAVAILABLE: &str =
    "No session mux backend available. Install tmux, or set sessions.mux to auto|tmux.";

pub(super) fn next_name(base: &str, sessions: &[Workspace]) -> String {
    let used = sessions
        .iter()
        .flat_map(|s| [s.name.as_str(), s.actual.as_str()])
        .collect::<HashSet<_>>();
    let mut index = 2;
    loop {
        let name = format!("{base}--{index}");
        if !used.contains(name.as_str()) && !used.contains(super::mux::physical(&name).as_str()) {
            return name;
        }
        index += 1;
    }
}

fn available() -> bool {
    env::var_os("PATH").is_some_and(|paths| {
        !paths.is_empty()
            && env::split_paths(&paths).any(|dir| {
                dir.join("tmux")
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
    })
}

// A relative registry selector containing ".." needs Node's lexical
// resolution. Resolving symlinks first could select a different project.
fn registered<'a>(
    data: &'a serde_json::Value,
    request: &str,
    path: &Path,
) -> Option<(&'a serde_json::Value, String)> {
    registry::entries(data).find(|(row, name)| {
        name == request
            || row["projectDir"]
                .as_str()
                .is_some_and(|p| Path::new(p) == path)
    })
}

struct Start<'a> {
    registry: &'a serde_json::Value,
    base: String,
    suffix: Option<&'a str>,
    new: bool,
    detach: bool,
    up: bool,
    no_interactive: bool,
    input: &'a ExecutionEnv,
    scope: Scope,
    global: &'a Path,
    plain: bool,
}

impl Start<'_> {
    // Use this executable and the selected checkout. Running a second
    // "hack" found in PATH can select a different release or home.
    fn up(&self, mux: &Mux<'_>) -> io::Result<bool> {
        let root = self.input.root();
        notice(
            self.plain,
            "INFO",
            &format!("Running hack up -d in {}...", root.display()),
        )?;
        let mut cmd = std::process::Command::new(env::current_exe()?);
        cmd.current_dir(root).args(["up", "-d"]);
        if let Some(label) = &self.scope.env {
            cmd.args(["--env", label.as_deref().unwrap_or("base")]);
        }
        if self.no_interactive {
            cmd.arg("--no-interactive");
        }
        if crate::process::interrupted_exit(mux.signal).is_some() {
            return Ok(false);
        }
        let mut child = cmd.spawn()?;
        let mut forwarded = false;
        while child.try_wait()?.is_none() {
            let signal = mux.signal.load(std::sync::atomic::Ordering::Relaxed);
            if signal != 0 && !forwarded {
                // This is our unreaped child, in the caller's foreground
                // group. Never signal an existing tmux client or its group.
                unsafe {
                    libc::kill(child.id() as i32, signal as i32);
                }
                forwarded = true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // Like the original CLI, an up diagnostic by itself doesn't prevent
        // opening a repair workspace. A cancellation always ends the request.
        Ok(crate::process::interrupted_exit(mux.signal).is_none())
    }

    fn same_checkout(&self) -> bool {
        let Some(current) = registry::read(&self.global.with_file_name("projects.json")) else {
            return false;
        };
        let root = self.input.root();
        let identity = |data: &serde_json::Value| {
            registry::entries(data)
                .filter(|(entry, _)| {
                    entry["repoRoot"]
                        .as_str()
                        .is_some_and(|v| Path::new(v) == root)
                })
                .map(|(entry, name)| (entry["id"].clone(), name, entry["projectDir"].clone()))
                .collect::<Vec<_>>()
        };
        let original = identity(self.registry);
        !original.is_empty() && identity(&current) == original
    }

    fn create(&self, mux: &Mux<'_>) -> io::Result<ExitCode> {
        let mut reuse = None;
        let name = if let Some(suffix) = self.suffix {
            format!("{}--{suffix}", self.base)
        } else {
            let sessions = mux.sessions()?;
            if self.new {
                next_name(&self.base, &sessions)
            } else {
                reuse = sessions.into_iter().find(|s| s.name == self.base);
                self.base.clone()
            }
        };
        // The listing can take a full client deadline. Recheck the
        // registry as well as the files before creating or attaching.
        let root = self.input.root();
        let Some(values) = self
            .input
            .workspace(mux.signal, self.scope.service())
            .filter(|_| config::select(root, self.global) == Some(Mode::Tmux))
            .filter(|_| {
                registry::read(&self.global.with_file_name("projects.json")).as_ref()
                    == Some(self.registry)
            })
        else {
            return error(false, "Workspace inputs changed. Nothing was created.");
        };
        self.input.warn_permissions();
        if reuse.is_some() {
            let message = if self.detach {
                "Workspace ready"
            } else {
                "Attaching to existing workspace"
            };
            notice(self.plain, "INFO", &format!("{message}: {name}"))?;
        }
        if self.up {
            if !self.up(mux)? {
                return Ok(ExitCode::FAILURE);
            }
            if self
                .input
                .workspace(mux.signal, self.scope.service())
                .as_ref()
                != Some(&values)
                || config::select(root, self.global) != Some(Mode::Tmux)
                || !self.same_checkout()
            {
                return error(
                    false,
                    "Workspace inputs changed during startup. Inspect the project before attaching.",
                );
            }
        }
        if let Some(original) = reuse {
            if self.detach {
                return Ok(ExitCode::SUCCESS);
            }
            return mux.attach(&original.actual);
        }
        create_workspace(mux, &name, root, values, self.detach, self.plain)
    }
}

fn create_workspace(
    mux: &Mux<'_>,
    name: &str,
    root: &Path,
    values: std::collections::BTreeMap<String, String>,
    detach: bool,
    plain: bool,
) -> io::Result<ExitCode> {
    let Some(path) = root.to_str() else {
        return error(false, "Invalid workspace path.");
    };
    let entries = values
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>();
    let mut words = vec!["new-session", "-d", "-s", name, "-c", path];
    for pair in &entries {
        words.extend(["-e", pair.as_str()]);
    }
    if !mux.source(&words)? {
        return error(false, &format!("Failed to create workspace: {name}"));
    }
    notice(plain, "INFO", &format!("Created workspace: {name}"))?;
    if detach {
        Ok(ExitCode::SUCCESS)
    } else {
        mux.attach(&super::mux::physical(name))
    }
}

pub(super) struct Picked<'a> {
    pub registry: &'a serde_json::Value,
    pub global: &'a Path,
    pub plain: bool,
    pub project: &'a str,
    pub path: Option<&'a str>,
    pub name: String,
    pub scope: Scope,
}
impl Picked<'_> {
    pub fn create(self, cmd: &Invocation, mux: &Mux<'_>) -> Option<io::Result<ExitCode>> {
        let cwd = env::current_dir().ok()?;
        let row = registry::entries(self.registry).find(|(_, n)| n == self.project);
        let mut path = self
            .path
            .filter(|s| !s.is_empty())
            .map(Path::new)
            .unwrap_or(&cwd);
        let project = if let Some((v, _)) = row {
            path = Path::new(v["repoRoot"].as_str()?);
            if v["projectDirName"] != ".hack"
                || v["projectDir"].as_str()? != path.join(".hack").to_str()?
            {
                return None;
            }
            Some(Project::exact(path, &path.join(".hack"))?)
        } else if self.path.is_some() {
            if cwd.ancestors().all(|p| {
                crate::inputs::absent(&p.join(".hack")) && crate::inputs::absent(&p.join(".dev"))
            }) {
                None
            } else {
                Some(Project::discover(&cwd, false).ok()?)
            }
        } else {
            return None;
        };
        let check = project.as_ref().map_or(cwd.as_path(), |p| &p.root);
        if config::select(check, self.global)? != Mode::Tmux || !available() {
            return Some(error(false, UNAVAILABLE));
        }
        let current = || {
            registry::read(&self.global.with_file_name("projects.json")).as_ref()
                == Some(self.registry)
        };
        let create = |values| {
            current().then(|| create_workspace(mux, &self.name, path, values, false, self.plain))
        };
        let Some(project) = project else {
            return create(Default::default());
        };
        let input = match ExecutionEnv::for_workspace(
            project,
            mux.home.clone().or_else(settings::home)?,
            self.scope.env.clone(),
            mux.signal,
        )? {
            Ok(input) => input,
            Err(message) => {
                return Some(crate::output::failure(
                    false,
                    "E_ENV_SOURCE_UNAVAILABLE",
                    &message,
                ));
            }
        };
        if let Some(message) = input.unknown_scope(self.scope.service()) {
            return Some(error(false, &message));
        }
        input.with_workspace(cmd, mux.signal, current, |input| {
            let values = input.workspace(mux.signal, self.scope.service())?;
            input.warn_permissions();
            create(values)
        })
    }
}
pub(super) fn run(
    cmd: &Invocation,
    mux: &Mux<'_>,
    global: &Path,
    plain: bool,
) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "@project",
        "name",
        "detach",
        "up",
        "new",
        "no-interactive",
        "service",
        "env",
    ]) {
        return None;
    }
    let Some(request) = cmd.value("@project").filter(|s| !s.is_empty()) else {
        return Some(error(
            false,
            "No project specified. Use: hack session start <project>",
        ));
    };
    let path = std::path::absolute(request).ok()?;
    let data = registry::read(&global.with_file_name("projects.json"))?;
    if path
        .components()
        .any(|p| p == std::path::Component::ParentDir)
    {
        return None;
    }
    let Some((row, base)) = registered(&data, request, &path) else {
        return Some(error(false, &format!("Project not found: {request}")));
    };
    let root = Path::new(row["repoRoot"].as_str()?);
    let dir = Path::new(row["projectDir"].as_str()?);
    if row["projectDirName"] != ".hack" || dir != root.join(".hack") {
        return None;
    }
    let suffix = cmd
        .value("name")
        .filter(|s| !s.is_empty())
        .map(settings::trim);
    if !literal(&base) || suffix.is_some_and(|s| !literal(s)) {
        return None;
    }
    let scope = Scope::explicit(cmd)?;
    if let Err(message) = scope.valid() {
        return Some(crate::output::usage(false, &cmd.path, message));
    }
    let base = scope.name(base);
    let input = match ExecutionEnv::for_workspace(
        Project::exact(root, dir)?,
        mux.home.clone().or_else(settings::home)?,
        scope.env.clone(),
        mux.signal,
    )? {
        Ok(input) => input,
        Err(message) => {
            return Some(crate::output::failure(
                false,
                "E_ENV_SOURCE_UNAVAILABLE",
                &message,
            ));
        }
    };
    // The existing session handler also resolves the environment before
    // reusing a workspace. A refusal cannot be turned into a successful reuse.
    if let Some(message) = input.unknown_scope(scope.service()) {
        return Some(error(false, &message));
    }
    // Migrate only after checking the selected configuration and registry.
    match config::select(root, global)? {
        Mode::Tmux if available() => {}
        Mode::Tmux | Mode::Disabled => return Some(error(false, UNAVAILABLE)),
        Mode::Removed => return Some(error(false, super::REMOVED)),
        Mode::Native | Mode::Conflict => return None,
    }
    input.with_workspace(
        cmd,
        mux.signal,
        || {
            registry::read(&global.with_file_name("projects.json")).as_ref() == Some(&data)
                && config::select(root, global) == Some(Mode::Tmux)
        },
        |input| {
            input.workspace(mux.signal, scope.service())?;
            Some(
                Start {
                    registry: &data,
                    base,
                    suffix,
                    new: cmd.flag("new"),
                    detach: cmd.flag("detach"),
                    up: cmd.flag("up"),
                    no_interactive: cmd.flag("no-interactive"),
                    input,
                    scope,
                    global,
                    plain,
                }
                .create(mux),
            )
        },
    )
}
