//! Native startup hooks and persistent host processes share the lifecycle shell, process group,
//! output masking and private journal with Compose. The caller owns the
//! Direct VM operation and checks it before and after every child.
use super::{child::Output, failure::Tail, journal::Journal, *};
use crate::config::ExecutionEnv;
use std::process::Stdio;
#[cfg(direct_authored)]
mod authored;
mod declarations;
mod helpers;
mod processes;
use declarations::definition;

#[derive(Default)]
pub(crate) struct NativeHooks(
    Binding,
    #[cfg(direct_authored)] Option<Box<authored::Processes>>,
);

#[derive(Default)]
enum Binding {
    #[default]
    Empty,
    Legacy(Box<Session>),
    #[cfg(direct_authored)]
    Authored(Box<crate::compose::authored::hooks::direct::Direct>),
}

impl NativeHooks {
    fn legacy(&self) -> Option<&Session> {
        if let Binding::Legacy(session) = &self.0 {
            Some(session)
        } else {
            None
        }
    }

    #[cfg(direct_authored)]
    pub(crate) fn authored(hooks: crate::compose::authored::hooks::direct::Direct) -> Self {
        Self(Binding::Authored(Box::new(hooks)), None)
    }
}

struct Session {
    definition: Definition,
    processes: processes::Processes,
    shared: helpers::Shared,
    project: Project,
    name: String,
    source: Option<ExecutionEnv>,
    env: Values,
    mask: Matcher,
    output: Output,
}

pub(crate) enum HookFailure {
    Changed,
    Process,
    Helper,
    Interrupted,
    Shutdown {
        stopped: bool,
        code: Option<i32>,
    },
    Unavailable,
    Exit {
        phase: &'static str,
        code: i32,
        hint: Option<String>,
    },
}

impl HookFailure {
    pub(crate) fn show(self, json: bool) -> io::Result<ExitCode> {
        let failure = |message: &str| output::failure(json, "E_LIFECYCLE_FAILED", message);
        match self {
            Self::Shutdown { stopped, code } => {
                let phase = if stopped { "after" } else { "before" };
                let suffix = if stopped {
                    "native graph cleanup was confirmed and data retained"
                } else {
                    "cleanup was not requested"
                };
                let status = code.map_or_else(String::new, |n| format!(" (exit {n})"));
                output::closed(
                    json,
                    &format!("Native down {phase} hook failed{status}; {suffix}."),
                )
            }
            Self::Helper => failure(
                "Could not confirm the shared helper operation. Check hack ps and the helper state before retrying.",
            ),
            Self::Process => failure(
                "Hack could not confirm the lifecycle process. Check hack host ps before retrying.",
            ),
            Self::Interrupted => {
                failure("Native down hook completion is unknown; inspect before retrying.")
            }
            Self::Changed => failure(
                "Native startup inputs changed during a lifecycle hook. Check hack ps before retrying.",
            ),
            Self::Unavailable => failure(
                "Native startup could not complete the lifecycle hook. Check hack ps before retrying.",
            ),
            Self::Exit {
                phase,
                code: 80,
                hint,
            } => {
                let mut detail = json!({"exitCode":80,"phase":phase,"humanActionRequired":true,"retryable":false});
                let suffix = match hint {
                    Some(hint) => {
                        detail["hint"] = json!(hint);
                        format!("do not retry automatically. {hint}")
                    }
                    None => "values omitted.".to_string(),
                };
                output::with_detail(
                    json,
                    "E_LIFECYCLE_HUMAN_REQUIRED",
                    &format!(
                        "Lifecycle (native up {phase}) requires human action (exit 80); {suffix}"
                    ),
                    detail,
                )
            }
            Self::Exit {
                phase: "before",
                code,
                ..
            } => failure(&format!(
                "Lifecycle (native up before) failed (exit {code}); values omitted."
            )),
            Self::Exit { .. } => {
                failure("Native up lifecycle readiness hook failed; values omitted.")
            }
        }
    }
}

enum Source<'a> {
    Recovery,
    Start(Option<String>),
    Stop(
        &'a crate::saved::direct::Run,
        Option<&'a crate::config::HookBatch>,
    ),
}
impl NativeHooks {
    pub(crate) fn supported(config: &Value) -> Option<()> {
        let d = definition(config)?;
        let helpers = config
            .pointer("/lifecycle/sharedHelpers")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        ((!helpers && d.empty()) || settings::var("HACK_AUTOSTART_LOGIN")?.is_empty()).then_some(())
    }

    pub(crate) fn prepare(
        project: &Project,
        home: &Path,
        compose: &crate::compose::Compose,
        branch: Option<&str>,
        overlay: Option<String>,
        signal: &AtomicUsize,
        detached: bool,
    ) -> Option<Self> {
        Self::load(
            project,
            home,
            compose,
            branch,
            Source::Start(overlay),
            signal,
            if detached {
                Output::Journal
            } else {
                Output::Separate
            },
        )
    }

    pub(crate) fn for_stop(
        project: &Project,
        home: &Path,
        compose: &crate::compose::Compose,
        branch: Option<&str>,
        run: &crate::saved::direct::Run,
        signal: &AtomicUsize,
        json: bool,
    ) -> Option<Self> {
        Self::load(
            project,
            home,
            compose,
            branch,
            if run.direct.phase != crate::saved::direct::Phase::Running {
                // An interrupted start never admitted shutdown hooks. Its
                // host session still needs retiring, even without a key.
                Source::Recovery
            } else {
                Source::Stop(run, None)
            },
            signal,
            if json {
                Output::Stderr
            } else {
                Output::Separate
            },
        )
    }

    pub(crate) fn for_worker(
        project: &Project,
        home: &Path,
        compose: &crate::compose::Compose,
        branch: Option<&str>,
        run: &crate::saved::direct::Run,
        batch: Option<&crate::config::HookBatch>,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let prepared = Self::load(
            project,
            home,
            compose,
            branch,
            Source::Stop(run, batch),
            signal,
            Output::Journal,
        )?;
        prepared.has_owner_work().then_some(prepared)
    }

    fn load(
        project: &Project,
        home: &Path,
        compose: &crate::compose::Compose,
        branch: Option<&str>,
        binding: Source<'_>,
        signal: &AtomicUsize,
        output: Output,
    ) -> Option<Self> {
        let name = compose.name.as_str();
        let definition = if matches!(binding, Source::Recovery) {
            Definition::default()
        } else {
            definition(&compose.settings)?
        };
        let starting = matches!(binding, Source::Start(_));
        let name = branch.map_or_else(|| name.to_owned(), |b| format!("{name}--{b}"));
        let controller = controller::Controller::for_native(
            &project.dir,
            &compose.name,
            &name,
            branch,
            starting,
        )?;
        let stopping = !definition.down_before.is_empty() || !definition.down_after.is_empty();
        let shared = helpers::Shared::prepare(&compose.settings, &name, starting, signal)?;
        if !shared.active()
            && !controller.active()
            && (definition.empty() || (!starting && !stopping))
        {
            return Some(Self::default());
        }
        if !settings::var("HACK_AUTOSTART_LOGIN")?.is_empty()
            || !crate::compose::valid_project(&name)
        {
            return None;
        }
        if starting && processes::selected(&definition) {
            processes::preflight(project, &compose.settings, signal)?;
        }
        let processes = processes::Processes {
            controller,
            base: compose.name.clone(),
            branch: branch.map(str::to_owned),
            config: compose.settings.clone(),
        };
        // Down uses the startup selection, even if the named overlay or
        // project default has changed since this generation started.
        let (source, env, mask) = match binding {
            Source::Recovery => (None, Values::new(), Matcher::for_hooks(&[])),
            Source::Stop(run, batch) if !stopping || run.unmanaged_environment => {
                if batch.is_some() {
                    return None;
                }
                (None, Values::new(), Matcher::for_hooks(&[]))
            }
            selected => {
                let (overlay, required, batch) = match selected {
                    Source::Recovery => return None,
                    Source::Start(name) => (name, false, None),
                    Source::Stop(run, batch) if run.base_only_environment => (None, false, batch),
                    Source::Stop(run, batch) => (run.effective_env_name.clone(), true, batch),
                };
                let source = ExecutionEnv::native_hook(
                    project.clone(),
                    home.to_owned(),
                    overlay,
                    batch,
                    signal,
                )?;
                if required
                    && let Some(name) = &source.overlay
                    && !source.managed_files().iter().any(|file| {
                        file.ends_with(format!("hack.env.{name}.yaml"))
                            || file.ends_with(format!("hack.env.{name}.local.yaml"))
                    })
                {
                    return None;
                }
                // A service named host disables the dedicated host scope.
                let env = source.lifecycle_values(signal)?;
                let mask = Matcher::for_hooks(&source.hook_values(&env)?);
                (Some(source), env, mask)
            }
        };
        Some(Self(
            Binding::Legacy(Box::new(Session {
                definition,
                processes,
                shared,
                project: project.clone(),
                name,
                source,
                env,
                mask,
                output,
            })),
            #[cfg(direct_authored)]
            None,
        ))
    }

    pub(crate) fn before(
        &self,
        signal: &AtomicUsize,
        check: impl Fn() -> Option<()>,
    ) -> Result<(), HookFailure> {
        #[cfg(direct_authored)]
        if let Binding::Authored(hooks) = &self.0 {
            return hooks.run(true, false, signal, check);
        }
        if let Some(session) = self.legacy() {
            session.run(
                Phase::UpBefore,
                &session.definition.up_before,
                signal,
                check,
            )?;
        }
        Ok(())
    }

    /// Nothing runs on the host for this project.
    pub(crate) fn is_empty(&self) -> bool {
        #[cfg(direct_authored)]
        if self.1.is_some() {
            return false;
        }
        matches!(self.0, Binding::Empty)
    }

    pub(crate) fn has_after(&self) -> bool {
        #[cfg(direct_authored)]
        if let Binding::Authored(hooks) = &self.0 {
            return hooks.has_after();
        }
        self.legacy()
            .is_some_and(|s| !s.definition.up_after.is_empty())
    }
    pub(crate) fn after(
        &self,
        signal: &AtomicUsize,
        check: impl Fn() -> Option<()>,
    ) -> Result<(), HookFailure> {
        #[cfg(direct_authored)]
        if let Binding::Authored(hooks) = &self.0 {
            return hooks.run(true, true, signal, check);
        }
        if let Some(session) = self.legacy() {
            session.run(Phase::UpAfter, &session.definition.up_after, signal, check)?;
        }
        Ok(())
    }

    pub(crate) fn shutdown_batch(
        &self,
        signal: &AtomicUsize,
    ) -> Option<Option<crate::config::HookBatch>> {
        self.receipt(signal)?;
        #[cfg(direct_authored)]
        if let Binding::Authored(hooks) = &self.0
            && self.has_owner_work()
        {
            return hooks.batch(signal).map(Some);
        }
        if !self.has_stop() {
            return Some(None);
        }
        let session = self.legacy()?;
        let Some(source) = &session.source else {
            return Some(None);
        };
        if source.lifecycle_values(signal)? != session.env {
            return None;
        }
        source.shutdown_batch(signal)
    }
    pub(crate) fn has_stop(&self) -> bool {
        #[cfg(direct_authored)]
        if let Binding::Authored(hooks) = &self.0 {
            return hooks.has_stop();
        }
        self.legacy().is_some_and(|s| {
            !s.definition.down_before.is_empty() || !s.definition.down_after.is_empty()
        })
    }

    pub(crate) fn down(
        &self,
        stopped: bool,
        signal: &AtomicUsize,
        check: impl Fn() -> Option<()>,
    ) -> Result<(), HookFailure> {
        match &self.0 {
            Binding::Empty => Ok(()),
            Binding::Legacy(session) => {
                let (phase, steps) = if stopped {
                    (Phase::DownAfter, &session.definition.down_after)
                } else {
                    (Phase::DownBefore, &session.definition.down_before)
                };
                session.run(phase, steps, signal, check)
            }
            #[cfg(direct_authored)]
            Binding::Authored(hooks) => hooks.run(false, stopped, signal, check),
        }
        .map_err(|error| {
            let code = match error {
                HookFailure::Exit { code, .. } => Some(code),
                _ => None,
            };
            HookFailure::Shutdown { stopped, code }
        })
    }
}

impl Session {
    fn run(
        &self,
        phase: Phase,
        steps: &[CommandSpec],
        signal: &AtomicUsize,
        check: impl Fn() -> Option<()>,
    ) -> Result<(), HookFailure> {
        let current = || {
            if interrupted_exit(signal).is_some()
                || (phase != Phase::DownAfter && !self.shared.current(signal))
                || self.source.as_ref().is_some_and(|source| {
                    source.lifecycle_values(signal).as_ref() != Some(&self.env)
                })
                || check().is_none()
            {
                return Err(HookFailure::Changed);
            }
            Ok(())
        };
        let timing = phase.timing();
        for step in steps {
            if step.persistent {
                self.launch_process(step, signal, &current)?;
                continue;
            }
            let name = child::protected(&self.mask, &step.service);
            let mut command = child::command(
                &self.project.root,
                step,
                &self.env,
                crate::config::Engine::Native,
            )
            .ok_or(HookFailure::Unavailable)?;
            let mut journal = Journal::for_project(&self.project.dir, &self.name, &name);
            let label = format!("Lifecycle (native {} {timing})", phase.direction());
            if matches!(self.output, Output::Separate) {
                output::diagnostic(&format!("STEP: {label}: {name}"));
            }
            current()?;
            journal.append("meta", &format!("[start] {label}: {name}"));
            let stdin = if matches!(self.output, Output::Journal) {
                Stdio::null()
            } else {
                Stdio::inherit()
            };
            let mut tail = Tail::default();
            let mut task = Task::with_input(&mut command, Kind::Attached, stdin)
                .map_err(|_| HookFailure::Unavailable)?;
            task.sweep_on_exit();
            let code = child::pump(
                &mut task,
                signal,
                child::Stop::Forward,
                self.output,
                &mut journal,
                &mut tail,
                &self.mask,
            )
            .map_err(|_| HookFailure::Unavailable)?;
            drop(task);
            journal.append("meta", &format!("[end] {label}: exit {code}"));
            if code != 0 {
                return Err(HookFailure::Exit {
                    phase: timing,
                    code,
                    hint: tail.explicit(),
                });
            }
            current()?;
        }
        if phase == Phase::UpBefore {
            self.start_helpers(signal, &current)?;
            for step in &self.definition.processes {
                self.launch_process(step, signal, &current)?;
            }
        }
        Ok(())
    }
}
