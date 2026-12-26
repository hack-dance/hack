//! Add project policy and route observations to the same native service
//! snapshot used by ps. Neither a DNS lookup nor a lost reply may restart it.
use super::*;
use crate::{
    projects::NativeSummary,
    routes::{Backend, Lookups, Ready, Route},
};
use std::{collections::HashSet, sync::atomic::AtomicUsize};

pub(super) fn source(cmd: &Invocation, project: &Project) -> Option<Option<Authored>> {
    if cmd.path != "status" {
        return Some(None);
    }
    Some(Some(Authored::select(project, project.origin(cmd))?))
}

impl Status {
    pub(super) fn supplement(
        &mut self,
        cmd: &Invocation,
        project: &Project,
        file: Option<&Authored>,
        signal: &AtomicUsize,
    ) -> Option<()> {
        let Some(file) = file else {
            return (cmd.path != "status").then_some(());
        };
        let config = hack_config_compiler::read_document(file.text.as_bytes()).ok()?;
        let current = || {
            (file.unchanged()
                && config::selected_engine(Some((&config, &project.root)))? == Engine::Native)
                .then_some(())
        };
        current()?;
        self.summary = Some(NativeSummary::read(project, &config, || {
            self.routes(cmd, project, signal)
        })?);
        current()
    }

    fn routes(
        &self,
        cmd: &Invocation,
        project: &Project,
        signal: &AtomicUsize,
    ) -> Option<Vec<Ready>> {
        let mut lookups = Lookups::default();
        let mut seen = HashSet::new();
        let mut routes = Vec::new();
        for item in &self.items {
            if let Some(url) = &item.address
                && seen.insert(url)
            {
                let parsed = url::Url::parse(url).ok()?;
                routes.push(lookups.inspect(
                    Route {
                        url,
                        service: Some(&item.service),
                        serving: Some(item.state == "running"),
                        direct: None,
                        backend: Backend::Native(parsed.host_str()?, None),
                    },
                    signal,
                )?);
            }
        }
        if routes.is_empty() {
            let target = || config::routes::endpoint(cmd, signal).and_then(Result::ok);
            if let Some(site) = target() {
                if site.root != project.root {
                    return None;
                }
                let serving = match self.status {
                    "observed" => Some(
                        self.items
                            .iter()
                            .any(|r| r.service == site.service && r.state == "running"),
                    ),
                    "not_started" | "runtime_not_set_up" | "runtime_not_running" => Some(false),
                    _ => None,
                };
                routes.push(lookups.inspect(
                    Route {
                        url: &site.url,
                        service: Some(&site.service),
                        serving,
                        direct: None,
                        backend: Backend::Native(&site.dev, None),
                    },
                    signal,
                )?);
                if target()? != site {
                    return None;
                }
            }
        }
        Some(routes)
    }

    pub(super) fn initial(
        cmd: &Invocation,
        project: &Project,
        state: &'static str,
        timing: timings::Finite,
        current: impl Fn() -> bool,
    ) -> Option<io::Result<ExitCode>> {
        let mut observed = Self::empty(state, None);
        if cmd.path != "status" {
            return Some(timing.finish(None, false, || Report::Status(observed).print(cmd)));
        }
        let signals = QuitSignals::listen().ok()?;
        let file = source(cmd, project)?;
        let ready = observed.supplement(cmd, project, file.as_ref(), &signals.status);
        if let Some(exit) = interrupted_exit(&signals.status) {
            return Some(Ok(exit));
        }
        if ready.is_none() || !current() {
            return Some(Request::Status.failure(cmd.flag("json")));
        }
        Some(timing.finish(Some(&signals.status), false, || {
            Report::Status(observed).print(cmd)
        }))
    }
}
