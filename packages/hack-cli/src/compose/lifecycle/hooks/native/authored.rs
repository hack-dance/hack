//! An authored process set is identified by checkout and branch, like the
//! TypeScript controller. Only the Direct attempt that launched it can
//! reclaim it. A later definition cannot replace or adopt a session.
use super::*;
use crate::{
    compose::{
        authored::hooks::direct::{Direct, process_hooks},
        lifecycle::{
            controller::{Controller, ProcessContext},
            definition::Singleton,
        },
        resource::digest,
    },
    config::GraphPlan,
    saved::direct::{HostProcesses, Phase as GuestPhase, Run},
};
use hack_config_compiler::{
    environment::EnvironmentBinding,
    host::{HostConfig, HostConflict},
};
use hack_lifecycle_supervisor::protocol::Process;
use hack_runtime_core::Hex;
use sha2::{Digest, Sha256};
use std::cell::RefCell;

fn declaration(host: &HostConfig) -> Vec<CommandSpec> {
    host.processes
        .iter()
        .map(|(name, p)| CommandSpec {
            name: Some(name.clone()),
            service: name.clone(),
            text: "native-host-process-delivery".into(),
            cwd: Some(p.cwd.clone()),
            persistent: true,
            singleton: p.singleton.as_ref().map(|s| Singleton {
                ports: s.ports.iter().copied().map(u64::from).collect(),
                on_conflict: Some(
                    match s.on_conflict {
                        HostConflict::Adopt => "adopt",
                        HostConflict::Fail => "fail",
                    }
                    .into(),
                ),
            }),
        })
        .collect()
}

/// Resolve every invocation before the first effect. Never join argv
/// into a shell string or put managed values in the session environment.
fn commands(hooks: &Direct, host: &HostConfig) -> Option<Vec<Process>> {
    let reports = hooks.graph().environment().host.as_ref()?;
    process_hooks(host)
        .into_iter()
        .map(|hook| {
            let command = hooks.process_command(&hook)?;
            let env = controller::resolved(&command)?;
            let mask_environment = reports
                .get(&hook.name)?
                .bindings
                .iter()
                .filter(|(name, b)| {
                    matches!(b, EnvironmentBinding::Managed { .. })
                        && env.get(*name).is_some_and(|s| !s.is_empty())
                })
                .map(|(name, _)| name.clone())
                .collect();
            let process = Process {
                name: format!("service-{:x}", Hex(Sha256::digest(hook.name.as_bytes()))),
                display_name: Some(hook.name),
                cwd: command.get_current_dir()?.to_owned(),
                argv: std::iter::once(command.get_program())
                    .chain(command.get_args())
                    .map(|s| s.to_str().map(str::to_owned))
                    .collect::<Option<_>>()?,
                env,
                mask_environment,
            };
            process.validate().ok()?;
            Some(process)
        })
        .collect()
}

fn attempt(run: &Run) -> Option<String> {
    digest(&(
        "native-direct-host-v1",
        &run.run,
        &run.owner,
        &run.plan_id,
        &run.namespace,
    ))
}

pub(super) struct Processes {
    checkout: Project,
    controller: Controller,
    base: String,
    key: String,
    branch: Option<String>,
    steps: Vec<CommandSpec>,
    pending: RefCell<Option<Vec<Process>>>,
}

impl Processes {
    fn identity(project: &Project, branch: Option<&str>) -> Option<String> {
        let hash = format!(
            "{:x}",
            Hex(Sha256::new()
                .chain_update(project.root.as_os_str().as_encoded_bytes())
                .chain_update([0])
                .chain_update(serde_json::to_vec(&branch).ok()?)
                .finalize())
        );
        Some(hash[..24].to_owned())
    }

    fn select(project: &Project, branch: Option<&str>, name: &str, starting: bool) -> Option<Self> {
        let hash = Self::identity(project, branch)?;
        let key = format!("native-authored-{hash}");
        let base = format!("{name}-{}", &hash[..12]);
        let controller = Controller::for_native(&project.dir, &base, &key, branch, starting)?;
        Some(Self {
            checkout: project.clone(),
            controller,
            base,
            key,
            branch: branch.map(str::to_owned),
            steps: Vec::new(),
            pending: RefCell::new(None),
        })
    }
    fn preflight(&self, signal: &AtomicUsize) -> Option<()> {
        if controller::runner(&Value::Null)? {
            return crate::compose::supervisor::preflight(signal);
        }
        let file = crate::inputs::Authored::select(&self.checkout, &self.checkout.root)?;
        let doc = hack_config_compiler::read_document(file.text.as_bytes()).ok()?;
        let global = match settings::activated_cli_home().ok()? {
            Some(home) => home.join("hack.config.json"),
            None => settings::config_path()?,
        };
        crate::session::config::authored_tmux(&doc, &global)?;
        crate::compose::mux::lookup(&format!("{}--lifecycle", self.key), signal)?
            .is_none()
            .then_some(())?;
        file.unchanged().then_some(())
    }

    fn scope<'a>(
        &'a self,
        signal: &'a AtomicUsize,
        verify: &'a dyn Fn() -> Result<(), Error>,
    ) -> ProcessContext<'a> {
        ProcessContext {
            checkout: &self.checkout,
            engine: crate::config::Engine::Native,
            base: &self.base,
            project: &self.key,
            config: &Value::Null,
            up: &[],
            processes: &self.steps,
            branch: self.branch.as_deref(),
            overlay: None,
            signal,
            quiet: true,
            verify,
        }
    }

    fn row(&self) -> Option<Option<String>> {
        self.controller.receipt(&self.checkout.dir, &self.key)
    }
    fn receipt(&self, hash: &str) -> Option<String> {
        self.controller.bound_to(hash)?;
        digest(&(hash, self.row()?))
    }
    fn matches(&self, run: &Run) -> Option<()> {
        let HostProcesses::Ready { receipt } = run.host_processes.as_ref()? else {
            return None;
        };
        (self.receipt(&attempt(run)?)? == *receipt).then_some(())
    }

    fn recoverable(&self, run: &Run) -> Option<()> {
        self.controller.bound_to(&attempt(run)?)?;
        // A completed stop has already removed the controller row. An
        // interrupted stop may still owe retirement of that exact entry.
        if run.direct.phase == GuestPhase::Idle && self.row()?.is_none() {
            return self.controller.vacant(
                &self.checkout.dir,
                &self.key,
                matches!(run.host_processes, Some(HostProcesses::Ready { .. })),
            );
        }
        match run.host_processes.as_ref()? {
            HostProcesses::Pending if run.direct.phase != GuestPhase::Running => Some(()),
            HostProcesses::Ready { .. } => self.matches(run),
            _ => None,
        }
    }
    fn ready(&self, signal: &AtomicUsize) -> Option<()> {
        self.controller.ready(&self.scope(signal, &|| Ok(())))
    }
    pub(super) fn handoff(&self, plan: &str, signal: &AtomicUsize) -> Option<String> {
        self.ready(signal)?;
        digest(&(plan, self.row()?))
    }
    pub(super) fn retire(
        &self,
        signal: &AtomicUsize,
        current: impl Fn() -> Option<()>,
    ) -> Option<()> {
        current()?;
        self.row()?;
        self.controller
            .retire(&self.checkout.dir, &self.key, signal, current)
    }
}

impl NativeHooks {
    pub(crate) fn with_processes(
        mut self,
        project: &Project,
        branch: Option<&str>,
        signal: &AtomicUsize,
        prior: Option<&Run>,
    ) -> Option<Self> {
        let Binding::Authored(hooks) = &self.0 else {
            return None;
        };
        let plan = &hooks.graph().plan;
        let host = plan.host.as_ref()?;
        if host.processes.is_empty() {
            return prior
                .is_none_or(|r| r.host_processes.is_none())
                .then_some(self);
        }
        let starting = hooks.starting();
        if starting != prior.is_none() {
            return None;
        }
        let mut assets = Processes::select(project, branch, &plan.name, starting)?;
        assets.steps = declaration(host);
        if let Some(run) = prior {
            assets.matches(run)?;
        } else {
            assets.preflight(signal)?;
            assets.pending.replace(Some(commands(hooks, host)?));
        }
        self.1 = Some(Box::new(assets));
        Some(self)
    }
    /// Stopping publishes idle before retiring the controller. A later
    /// edit may have removed the entire host section. Check the original
    /// branch slot even if the replacement plan has no processes.
    pub(crate) fn retired_processes(
        project: &Project,
        branch: Option<&str>,
        run: &Run,
    ) -> Option<()> {
        let hash = Processes::identity(project, branch)?;
        Controller::default().vacant(
            &project.dir,
            &format!("native-authored-{hash}"),
            matches!(run.host_processes, Some(HostProcesses::Ready { .. })),
        )
    }

    pub(crate) fn recover_processes(
        project: &Project,
        branch: Option<&str>,
        name: &str,
        run: &Run,
    ) -> Option<Self> {
        let assets = Processes::select(project, branch, name, false)?;
        assets.recoverable(run)?;
        Some(Self(Binding::Empty, Some(Box::new(assets))))
    }
    pub(crate) fn confirm_processes(
        project: &Project,
        branch: Option<&str>,
        signal: &AtomicUsize,
        graph: &GraphPlan,
        run: &Run,
    ) -> Option<()> {
        let Some(host) = graph.plan.host.as_ref().filter(|h| !h.processes.is_empty()) else {
            return run.host_processes.is_none().then_some(());
        };
        let mut assets = Processes::select(project, branch, &graph.plan.name, false)?;
        assets.steps = declaration(host);
        assets.matches(run)?;
        assets.ready(signal)
    }
    pub(crate) fn start_processes(
        &self,
        run: &Run,
        signal: &AtomicUsize,
        current: impl Fn() -> Option<()>,
    ) -> Option<String> {
        let assets = self.1.as_ref()?;
        if run.host_processes != Some(HostProcesses::Pending) {
            return None;
        }
        let hash = attempt(run)?;
        let commands = assets.pending.take()?;
        let verify = || current().ok_or_else(conflict);
        let scope = assets.scope(signal, &verify);
        assets.preflight(signal)?;
        for (step, process) in assets.steps.iter().zip(commands) {
            current()?;
            assets
                .controller
                .start_prepared(&scope, step, &Values::new(), process, &hash)
                .ok()?;
        }
        current()?;
        assets.ready(signal)?;
        let receipt = assets.receipt(&hash)?;
        current()?;
        Some(receipt)
    }
}
