//! Check all four phases before startup, then recheck the selected
//! source and the caller's lease for each command.
use super::{Consumer::DirectHook, EnvironmentBinding, GraphPlan, HostHook, child, supported_for};
use crate::{compose::HookFailure, config::HookBatch, process::KEY_MATERIAL};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

/// Process commands share the compiler's target and environment rules
/// with finite hooks. Keep startup and singleton policy on the declaration.
pub(crate) fn process_hooks(host: &hack_config_compiler::host::HostConfig) -> Vec<HostHook> {
    host.processes
        .iter()
        .map(|(name, p)| HostHook {
            name: name.clone(),
            command: p.command.clone(),
            cwd: p.cwd.clone(),
            environment: p.environment.clone(),
            env_target: p.env_target.clone(),
        })
        .collect()
}

pub(crate) fn qualified(graph: &GraphPlan) -> bool {
    let Some(host) = &graph.plan.host else {
        return graph.environment().host.is_none() && graph.plan.host_bindings.is_none();
    };
    if !cfg!(direct_finite) || (!host.processes.is_empty() && !cfg!(direct_processes)) {
        return false;
    }
    let processes = process_hooks(host);
    let lifecycle = !processes.is_empty() || graph.plan.host_bindings.is_some();
    // The runtime checks the selected route and storage against its
    // Direct VM process permit during preview, before any hook runs.
    let Some(reports) = &graph.environment().host else {
        return false;
    };
    let mut names = std::collections::BTreeSet::new();
    let phases = [
        &host.up.before,
        &host.up.after,
        &host.down.before,
        &host.down.after,
        &processes,
    ];
    phases.iter().all(|hooks| {
        supported_for(graph, hooks, DirectHook)
            && hooks.iter().all(|hook| {
                names.insert(&hook.name)
                    && reports.get(&hook.name).is_some_and(|e| {
                        e.bindings.iter().all(|(name, b)| {
                            !KEY_MATERIAL.contains(&name.as_str())
                                && match b {
                                    EnvironmentBinding::Endpoint { .. } => lifecycle,
                                    EnvironmentBinding::Managed { key, .. } => {
                                        !KEY_MATERIAL.contains(&key.as_str())
                                    }
                                    _ => true,
                                }
                        })
                    })
            })
    }) && !names.is_empty()
        && names.len() == reports.len()
}

fn prepare(
    graph: &GraphPlan,
    root: &Path,
    hooks: &[HostHook],
) -> Option<Vec<std::process::Command>> {
    super::prepare_for(graph, root, hooks, DirectHook)
}

pub(crate) struct Direct {
    graph: Arc<GraphPlan>,
    root: PathBuf,
    plan: String,
    startup: Option<Instant>,
    worker: bool,
}

impl Direct {
    pub(crate) fn new(
        graph: Arc<GraphPlan>,
        root: &Path,
        plan: &str,
        startup: Option<Instant>,
        worker: bool,
    ) -> Option<Self> {
        if !qualified(&graph) {
            return None;
        }
        let host = graph.plan.host.as_ref()?;
        // Resolve all selected commands before the first one can run.
        // A stop-only owner must never request startup-only credentials.
        if startup.is_some() {
            prepare(&graph, root, &host.up.before)?;
            prepare(&graph, root, &host.up.after)?;
        }
        prepare(&graph, root, &host.down.before)?;
        prepare(&graph, root, &host.down.after)?;
        Some(Self {
            graph,
            root: root.into(),
            plan: plan.to_owned(),
            startup,
            worker,
        })
    }

    pub(crate) fn graph(&self) -> &GraphPlan {
        &self.graph
    }

    pub(crate) fn starting(&self) -> bool {
        self.startup.is_some()
    }

    pub(crate) fn process_command(&self, hook: &HostHook) -> Option<std::process::Command> {
        self.startup?;
        super::prepared(&self.graph, &self.root, hook, DirectHook)
    }

    pub(crate) fn receipt(&self, signal: &AtomicUsize) -> Option<String> {
        self.graph.check(signal)?;
        Some(self.plan.clone())
    }

    pub(crate) fn batch(&self, signal: &AtomicUsize) -> Option<HookBatch> {
        self.graph.shutdown_batch(&self.plan, signal)
    }

    pub(crate) fn has_stop(&self) -> bool {
        self.graph
            .plan
            .host
            .as_ref()
            .is_some_and(|h| !h.down.before.is_empty() || !h.down.after.is_empty())
    }

    pub(crate) fn has_after(&self) -> bool {
        self.graph
            .plan
            .host
            .as_ref()
            .is_some_and(|h| !h.up.after.is_empty())
    }

    pub(crate) fn run(
        &self,
        up: bool,
        after: bool,
        signal: &AtomicUsize,
        check: impl Fn() -> Option<()>,
    ) -> Result<(), HookFailure> {
        let host = self.graph.plan.host.as_ref().ok_or(HookFailure::Changed)?;
        let (phase, end) = if up {
            (&host.up, self.startup.ok_or(HookFailure::Changed)?)
        } else {
            (&host.down, Instant::now() + Duration::from_secs(45))
        };
        let hooks: &[HostHook] = if after { &phase.after } else { &phase.before };
        if hooks.is_empty() {
            return Ok(());
        }
        let ready = || {
            signal.load(Ordering::Relaxed) == 0
                && Instant::now() < end
                && self.graph.check(signal).is_some()
                && check().is_some()
        };
        if !ready() {
            return Err(HookFailure::Changed);
        }
        let commands = prepare(&self.graph, &self.root, hooks).ok_or(HookFailure::Unavailable)?;
        for command in commands {
            if !ready() {
                return Err(HookFailure::Changed);
            }
            // Never lend the detached worker's registration socket to a child.
            let (code, _) = child::run(command, true, end, signal, !self.worker)
                .map_err(|_| HookFailure::Unavailable)?;
            if code != 0 {
                return Err(HookFailure::Exit {
                    phase: if after { "after" } else { "before" },
                    code: i32::from(code),
                    hint: None,
                });
            }
            if !ready() {
                return Err(HookFailure::Changed);
            }
        }
        Ok(())
    }
}
