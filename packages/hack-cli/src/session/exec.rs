//! Scope is selected before the first tmux request and read again after
//! resolving the exact session. Mutation never crosses the fallback boundary.
use super::{Mode, Mux, config, error, notice, project_key, scope::Scope};
use crate::{
    cli::Invocation,
    compose::Compose,
    config::ExecutionEnv,
    output,
    project::{self, Project, registry},
    settings,
};
use std::{
    env, io,
    path::{Path, PathBuf},
    process::ExitCode,
};

pub(super) struct Request<'a> {
    pub command: &'a str,
    cmd: &'a Invocation,
    input: Input,
}
enum Input {
    Plain,
    Unknown,
    Unavailable(String),
    Managed(Box<Managed>),
}
struct Managed {
    scope: Scope,
    env: ExecutionEnv,
    registry: serde_json::Value,
    path: PathBuf,
}

fn current(name: &str) -> Option<Option<Project>> {
    let cwd = env::current_dir().ok()?;
    match Project::discover(&cwd, false) {
        Ok(p) => {
            let cfg = Compose::settings(&p, &cwd)?;
            let derived = project::slug(p.root.file_name()?.to_str()?)?;
            let configured = cfg
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(settings::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&derived);
            Some((name == configured).then_some(p))
        }
        Err(_)
            if cwd.ancestors().all(|root| {
                crate::inputs::absent(&root.join(".hack"))
                    && crate::inputs::absent(&root.join(".dev"))
            }) =>
        {
            Some(None)
        }
        Err(_) => None,
    }
}

impl<'a> Request<'a> {
    pub fn read(cmd: &'a Invocation, mux: &Mux<'_>, global: &Path, name: &str) -> Option<Self> {
        let command = cmd.value("@command")?;
        let base = project_key(name);
        let path = global.with_file_name("projects.json");
        let data = registry::read(&path)?;
        let entry = registry::entries(&data).find(|(_, n)| n == base);
        let project = if let Some((row, _)) = entry {
            let root = Path::new(row["repoRoot"].as_str()?);
            if !root.is_absolute()
                || root.canonicalize().ok()? != root
                || matches!(config::select(root, global)?, Mode::Native | Mode::Conflict)
            {
                return None;
            }
            Some((root, Path::new(row["projectDir"].as_str()?)))
        } else {
            None
        };
        let explicit = Scope::explicit(cmd)?;
        let requested = explicit.selected();
        let scope = explicit.inherit(Scope::inferred(name)?);
        if !scope.selected() {
            return Some(Self {
                command,
                cmd,
                input: Input::Plain,
            });
        }
        let project = match project {
            Some((root, dir)) => Some(Project::exact(root, dir)?),
            None => current(base)?,
        };
        let input = if let Some(project) = project {
            let env = match ExecutionEnv::for_workspace(
                project,
                mux.home.clone().or_else(settings::home)?,
                scope.env.clone(),
                mux.signal,
            )? {
                Ok(env) => env,
                Err(message) => {
                    return Some(Self {
                        command,
                        cmd,
                        input: Input::Unavailable(message),
                    });
                }
            };
            Input::Managed(Box::new(Managed {
                scope,
                env,
                registry: data,
                path,
            }))
        } else if requested {
            Input::Unknown
        } else {
            Input::Plain
        };
        Some(Self {
            command,
            input,
            cmd,
        })
    }

    pub fn run(
        &self,
        mux: &Mux<'_>,
        workspace: &super::Workspace,
        target: &str,
        plain: bool,
    ) -> io::Result<ExitCode> {
        let name = workspace.name.as_str();
        let submit = |text: &str| {
            mux.source(&[
                "send-keys",
                "-t",
                &format!("{target}:"),
                "--",
                text,
                "Enter",
            ])
        };
        let accepted = match &self.input {
            Input::Plain => submit(self.command)?,
            Input::Unavailable(message) => {
                return output::failure(false, "E_ENV_SOURCE_UNAVAILABLE", message);
            }
            Input::Unknown => {
                return error(
                    false,
                    &format!("Unable to resolve project env for workspace: {name}"),
                );
            }
            Input::Managed(s) => {
                if let Err(msg) = s.scope.valid() {
                    return output::usage(false, "session exec", msg);
                }
                if let Some(msg) = s.env.unknown_scope(s.scope.service()) {
                    return error(false, &msg);
                }
                let current = || registry::read(&s.path).as_ref() == Some(&s.registry);
                return s
                    .env
                    .with_workspace(self.cmd, mux.signal, current, |env| {
                        let values = env
                            .workspace(mux.signal, s.scope.service())
                            .filter(|_| current())?;
                        env.warn_permissions();
                        Some(
                            super::delivery::send(&values, self.command, |text| {
                                if !submit(text)? {
                                    return Ok(false);
                                }
                                // The pane may already be queued. Closing the private
                                // channel without a frame prevents stale delivery.
                                Ok(mux.sessions()?.contains(workspace)
                                    && current()
                                    && env.workspace(mux.signal, s.scope.service()).as_ref()
                                        == Some(&values)
                                    && crate::process::interrupted_exit(mux.signal).is_none())
                            })
                            .and_then(|sent| self.report(sent, plain, name)),
                        )
                    })
                    .unwrap_or_else(|| {
                        error(false, "Workspace inputs changed. Nothing was sent.")
                    });
            }
        };
        self.report(accepted, plain, name)
    }

    fn report(&self, accepted: bool, plain: bool, name: &str) -> io::Result<ExitCode> {
        if accepted {
            notice(
                plain,
                "SUCCESS",
                &format!("Sent command to {name}: {}", self.command),
            )
        } else {
            error(
                false,
                &format!("Failed to send command to workspace: {name}"),
            )
        }
    }
}
