//! Authored addresses come from the selected compilation. Status is a
//! bounded observation of that service. Only a matching receipt and live
//! listener can enable the compiler's localhost alternative.
mod saved;
use super::*;
use crate::routes::{Backend, Route};
use std::sync::atomic::AtomicUsize;

fn serving(
    project: &Project,
    exe: &Path,
    branch: Option<&str>,
    site: &config::routes::Endpoint,
    local: Option<String>,
    signal: &AtomicUsize,
) -> Option<(bool, Option<String>)> {
    if !cfg!(target_os = "macos") || native::platform_refusal().is_some() {
        return None;
    }
    let home = native::selected_home()?;
    let path = native::bundled(exe)?;
    if absent(&home) && no_native_state(&project.dir) {
        return Some((false, None));
    }
    let mut candidate = Candidate::discover_installed(&home).ok()?;
    candidate.executable = path.clone();
    let saved = Selection::inspect(project, &home, branch, &candidate)?;
    saved.check()?;
    let Some(receipt) = saved.receipt.as_ref() else {
        return (!saved.pending()).then_some((false, None));
    };
    let binary = RuntimeFile::open(&path)?;
    let run = saved.run.as_ref()?;
    let check = || {
        binary.check(&path)?;
        saved.check()?;
        project.unchanged().then_some(())?;
        binary.check(&path)
    };
    check()?;
    let selected = run.clone();
    let reply = bounded_read(signal, Duration::from_secs(15), move || {
        Request::Status.invoke(&candidate, &selected)
    })?;
    check()?;
    let Report::Status(view) = observe::interpreted(&Request::Status, run, receipt, reply)? else {
        return None;
    };
    match view.status {
        "observed" => {
            let running = view
                .items
                .iter()
                .any(|item| item.service == site.service && item.state == "running");
            let alias = local.filter(|name| {
                running
                    && receipt
                        .resources()
                        .get(&format!("container:{}", site.service))
                        .and_then(|resource| resource.routing.as_ref())
                        .is_some_and(|route| {
                            route.port == site.target
                                && route.hostnames.contains(&site.dev)
                                && route.hostnames.contains(name)
                        })
                    && native::https::verified_relay(&home, &path)
                        .flatten()
                        .is_some_and(|port| {
                            url::Url::parse(&site.url)
                                .ok()
                                .and_then(|u| u.port_or_known_default())
                                == Some(port)
                        })
            });
            check()?;
            Some((running, alias))
        }
        "runtime_not_running" | "runtime_not_set_up" | "not_started" => Some((false, None)),
        _ => None,
    }
}

pub fn open(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "@target",
        "project",
        "path",
        "prefer",
        "branch",
        "json",
        "no-interactive",
    ]) {
        return None;
    }
    let json = cmd.flag("json");
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let project = match Project::select_bound(cmd)? {
        Ok(project) => project,
        Err(crate::project::Lookup::Changed) => return Some(intent::Failure::Changed.show(cmd)),
        Err(_) => return None,
    };
    if let Some(reply) = saved::open(cmd, exe, &project, signal) {
        return Some(reply);
    }
    let selected = config::routes::endpoint(cmd, signal);
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    let target = match selected? {
        Ok(target) if project.root == target.root => target,
        Ok(_) => return None,
        Err(reason) => return Some(reason.print(json)),
    };
    let observed = serving(
        &project,
        exe,
        cmd.value("branch"),
        &target,
        target.local_alias(cmd),
        signal,
    );
    let current = config::routes::endpoint(cmd, signal);
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    if !project.unchanged() || current.and_then(Result::ok).as_ref() != Some(&target) {
        return Some(output::failure(
            json,
            "E_CONFIG_INVALID",
            "The selected project or route changed while checking service status. Run hack open again.",
        ));
    }
    Route {
        url: &target.url,
        service: Some(&target.service),
        serving: observed.as_ref().map(|(running, _)| *running),
        direct: None,
        backend: Backend::Native(
            &target.dev,
            observed.as_ref().and_then(|(_, local)| local.as_deref()),
        ),
    }
    .show(json, None, signal)
}
