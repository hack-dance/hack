//! Read one registered base instance without creating state, refreshing
//! environment metadata, or selecting a different runtime on a failed read.
use super::{
    Client, Engine, Operation, Project, Reply, RuntimeFile, Store, bundled, config, prepare,
    selected_home, standard_transport,
};
use crate::inputs::absent;
use std::{path::Path, sync::atomic::AtomicUsize};

pub(crate) struct Item {
    pub service: String,
    pub state: String,
    pub completed: bool,
    pub exit_code: Option<i32>,
}

pub(crate) enum Observation {
    Unavailable,
    NotStarted,
    Pending,
    Degraded,
    Observed(Vec<Item>),
}

pub(crate) fn read(
    project: &Project,
    branch: Option<&str>,
    exe: &Path,
    signal: &AtomicUsize,
) -> Option<Observation> {
    read_scoped(project, branch, exe, signal, None, None, None)
}

/// This machine decision has no authority over a particular checkout.
/// Only Store::open can validate its identity and saved Direct enrollment.
pub(crate) struct Machine {
    binary: std::path::PathBuf,
    home: std::path::PathBuf,
}

impl Machine {
    pub(crate) fn selected(exe: &Path) -> Option<Option<Self>> {
        let Some(identity) = crate::standard::identity() else {
            return Some(None);
        };
        let binary = crate::standard::binary(exe, identity);
        if crate::standard::machine(binary.is_some())?.ok()?.0 != "native" {
            return Some(None);
        }
        Some(Some(Self {
            binary: binary?,
            home: selected_home()?,
        }))
    }

    pub(crate) fn observe(
        &self,
        project: &Project,
        exe: &Path,
        signal: &AtomicUsize,
    ) -> Option<Observation> {
        read_scoped(project, None, exe, signal, Some(self), None, None)
    }
}

/// A standard invocation binds the selected project. Its other
/// worktrees must still prove their own run, home and backend.
pub(crate) fn copy(
    project: &Project,
    branch: Option<&str>,
    exe: &Path,
    signal: &AtomicUsize,
    selected: &Path,
) -> Option<Observation> {
    read_scoped(project, branch, exe, signal, None, Some(selected), None)
}

/// Global Compose status can include a project pinned to Native. Return
/// only routes verified with the same observed Direct run as its services.
pub(crate) fn status(
    project: &Project,
    exe: &Path,
    signal: &AtomicUsize,
) -> Option<(Observation, Vec<crate::routes::Ready>)> {
    let mut routes = Vec::new();
    let observation = read_scoped(project, None, exe, signal, None, None, Some(&mut routes))?;
    Some((observation, routes))
}

fn read_scoped(
    project: &Project,
    branch: Option<&str>,
    exe: &Path,
    signal: &AtomicUsize,
    machine: Option<&Machine>,
    selected: Option<&Path>,
    routes: Option<&mut Vec<crate::routes::Ready>>,
) -> Option<Observation> {
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return None;
    }
    standard_transport()?;
    let home = selected_home()?;
    let binary = bundled(exe)?;
    let pin = RuntimeFile::pin_executable(&binary, true)?;
    let settings = super::definition::settings(project, &project.root)?;
    let validate = || {
        standard_transport()?;
        (project.unchanged()
            && selected_home()? == home
            && bundled(exe)? == binary
            && super::definition::settings(project, &project.root)? == settings
            && match machine {
                Some(machine) => {
                    machine.home == home
                        && machine.binary == binary
                        && crate::standard::binary(exe, crate::standard::identity()?)? == binary
                        && config::configured_engine(Some(&settings))?.is_none()
                }
                None if selected.is_some_and(|root| root != project.root)
                    && crate::standard::bound_runtime().is_some() =>
                {
                    crate::standard::selected(selected?)? == Some(Engine::Native)
                        && config::configured_engine(Some(&settings))? != Some(Engine::Compose)
                }
                None => {
                    config::selected_engine(Some((&settings, &project.root)))? == Engine::Native
                }
            })
        .then_some(())
    };
    validate()?;
    let client = Client {
        project,
        branch,
        home: &home,
        binary: &binary,
        pin,
        signal,
        validate: &validate,
        authority: &validate,
    };
    let Some(store) = Store::open(project, &home, branch, false) else {
        if machine.is_some() {
            return None;
        }
        prepare::first(project)?;
        let observation = if absent(&home) {
            Observation::Unavailable
        } else {
            crate::saved::Directory::hold(&home, true)?.check()?;
            Observation::NotStarted
        };
        validate()?;
        return Some(observation);
    };
    let Some(run) = store.run() else {
        if machine.is_some() {
            return None;
        }
        store.vacant()?;
        validate()?;
        return Some(Observation::NotStarted);
    };
    Some(match Operation::Ps.execute(&client, &store, run) {
        Some(Reply::Ps(mut report)) => {
            if let Some(routes) = routes {
                *routes = report.registered_routes(&client, run).unwrap_or_default();
                client.check(&store)?;
            }
            report.listing()
        }
        _ => Observation::Unavailable,
    })
}
