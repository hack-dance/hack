//! Translate only a live, matching VMM report. Bind forwarding to the
//! reviewed service and guest port, never to a caller-supplied destination.
use super::{
    Candidate, CandidateError, DirectVmmRuntime, Enrollment, Phase, Request, changed, invalid,
};
use crate::provider::{
    direct_vmm::{DirectVmmStackManifest, OWNER_UNCERTAIN, project_stack_dir, uncertain_owner},
    hot_reload, process,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    time::Duration,
};

#[derive(Serialize, Deserialize)]
struct Container {
    id: String,
    pid: u32,
    state: String,
    exit_code: i32,
    memory_current_bytes: u64,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Forward {
    pub(super) service_id: String,
    pub(super) guest_port: u16,
    #[serde(skip_serializing)]
    pub(super) vsock_port: u32,
    #[serde(skip_serializing)]
    pub(super) host_socket_path: PathBuf,
    host_port: u16,
    #[serde(skip_deserializing)]
    published: bool,
}

#[derive(Deserialize)]
pub(super) struct Status {
    pub(super) worker_pid: Option<i32>,
    proxy_pid: Option<u32>,
    state_dir: PathBuf,
    name: Option<String>,
    running: bool,
    proxy_running: bool,
    agent_ready: bool,
    boot_uuid: Option<String>,
    containers: Vec<Container>,
    pub(super) forwards: Vec<Forward>,
}

impl Status {
    pub fn absent(&self) -> bool {
        !self.running && !self.proxy_running && !self.agent_ready
    }
    fn cleared(&self) -> bool {
        self.absent()
            && self.name.is_none()
            && self.worker_pid.is_none()
            && self.proxy_pid.is_none()
            && self.boot_uuid.is_none()
            && self.containers.is_empty()
            && self.forwards.is_empty()
    }
    pub fn ready(&self) -> bool {
        self.running
            && self.agent_ready
            && self.boot_uuid.is_some()
            && (self.forwards.is_empty() || self.proxy_running)
    }
}

fn failed() -> CandidateError {
    CandidateError::new(
        "direct_stack_failed",
        "The direct VM operation did not complete. Check hack ps before retrying. Your data is retained.",
    )
}

/// Only a closed ownership refusal has its own recovery. Never pass on another
/// VMM diagnostic, which can contain guest output.
fn closed(error: CandidateError) -> CandidateError {
    if error.code == OWNER_UNCERTAIN {
        error
    } else {
        failed()
    }
}

pub(super) fn status(
    candidate: &Candidate,
    runtime: &DirectVmmRuntime,
    project: &Enrollment,
) -> Result<Status, CandidateError> {
    let result = runtime.ps(candidate, &project.id).map_err(closed)?;
    let value: Status = serde_json::from_value(result).map_err(|_| failed())?;
    if value.state_dir != project_stack_dir(candidate, &project.id)?
        || value.name.as_ref().is_some_and(|id| id != &project.id)
        || (!value.absent() && (value.name.is_none() || project.owner.phase == Phase::Idle))
        || (value.running && project.owner.boot.is_some() && value.boot_uuid != project.owner.boot)
        || (value.running && project.owner.phase == Phase::Running && project.owner.boot.is_none())
    {
        return Err(changed());
    }
    Ok(value)
}

pub(super) fn report(project: &Enrollment, mut status: Status) -> Result<Value, CandidateError> {
    let mut containers = BTreeSet::new();
    if status
        .containers
        .iter()
        .any(|c| !project.owner.services.contains(&c.id) || !containers.insert(&c.id))
    {
        return Err(changed());
    }
    let mut bound = BTreeSet::new();
    let mut hosts = BTreeSet::new();
    for port in &mut status.forwards {
        port.published = project
            .owner
            .published
            .get(&port.service_id)
            .is_some_and(|ports| ports.contains(&port.guest_port));
        if !project
            .owner
            .exposed
            .get(&port.service_id)
            .is_some_and(|ports| ports.contains(&port.guest_port))
            || !bound.insert((port.service_id.clone(), port.guest_port))
            || port.host_port == 0
            || !hosts.insert(port.host_port)
        {
            return Err(changed());
        }
    }
    let mut routes = Vec::new();
    if status.ready() {
        if bound.len() != project.owner.exposed.values().map(Vec::len).sum::<usize>() {
            return Err(changed());
        }
        for route in &project.owner.routes {
            let forward = status
                .forwards
                .iter()
                .find(|p| p.service_id == route.service && p.guest_port == route.target)
                .ok_or_else(changed)?;
            routes.push(
                json!({"service":route.service, "hostname":route.hostname, "target":route.target,
                "port":forward.host_port}),
            );
        }
    }
    Ok(json!({
        "phase":project.owner.phase, "boot":project.owner.boot, "plan":project.owner.plan,
        "running":status.running, "ready":status.ready(), "services":project.owner.services,
        "completed":project.owner.completed, "containers":status.containers,
        "forwards":if status.ready() { &status.forwards[..] } else { &[] }, "routes":routes,
    }))
}

/// The guest was ready, but its reply to a service start was not a confirmation.
/// Many causes share this reply, so the code names the step and never a cause.
/// Accept the VMM's exact error only. Anything else keeps the general failure.
fn unconfirmed_service(stderr: &[u8]) -> Option<CandidateError> {
    const REPLY: &[u8] = b"error: guest protocol error while starting stack service container: guest protocol Invalid\n";
    (stderr == REPLY).then(|| {
        CandidateError::new(
            "direct_service_unconfirmed",
            "The direct VM did not confirm that a service started.",
        )
    })
}

pub(super) fn invoke(
    candidate: &Candidate,
    runtime: &DirectVmmRuntime,
    project: &Enrollment,
    action: &str,
    args: &[String],
    bytes: &[u8],
    timeout_ms: u64,
) -> Result<Value, CandidateError> {
    let mut command = runtime.stack_command();
    command
        .args(["stack", action, "--state-dir"])
        .arg(project_stack_dir(candidate, &project.id)?)
        .arg("--json");
    if action == "up"
        && let Some(libkrun) = runtime.vmm().libkrun_path()
    {
        command.arg("--libkrun").arg(libkrun);
    }
    if action == "up"
        && let Some(skip) = hot_reload::SkipSetting::from_environment()?
    {
        command.env(hot_reload::PROVIDER_SKIP_SWITCH, skip);
    }
    command.args(args);
    let result =
        process::capture_private(command, bytes, Duration::from_millis(timeout_ms + 5000))?;
    // The guest's output can include managed values. It is only returned
    // through a successful, explicit exec/logs request, never as a diagnostic.
    if !result.status.success() {
        if let Some(error) = uncertain_owner(&result.stderr) {
            return Err(error);
        }
        if action == "up"
            && let Some(error) = unconfirmed_service(&result.stderr)
        {
            return Err(error);
        }
        if result
            .stderr
            .starts_with(b"error: guest session missing required v2 capabilities:")
        {
            return Err(CandidateError::new(
                "direct_guest_capabilities",
                "The guest agent does not support this direct VM operation. Use the matching native bundle and try again.",
            ));
        }
        return Err(failed());
    }
    serde_json::from_slice(&result.stdout).map_err(|_| failed())
}

pub(super) fn start(
    candidate: &Candidate,
    runtime: &DirectVmmRuntime,
    project: &Enrollment,
    manifest: &DirectVmmStackManifest,
    timeout_ms: u64,
    restart: bool,
) -> Result<String, CandidateError> {
    let mut args = vec!["--timeout-ms".to_owned(), timeout_ms.to_string()];
    if restart {
        args.push("--manifest-stdin".to_owned());
    } else {
        args.extend(["--manifest".to_owned(), "-".to_owned()]);
    }
    let mut value = serde_json::to_value(manifest).map_err(|_| invalid())?;
    // plan::compatible requires a single non-internal project network.
    // Approved hosts and isolated networks cannot select this path.
    value["internet"] = json!(true);
    let value = invoke(
        candidate,
        runtime,
        project,
        if restart { "restart" } else { "up" },
        &args,
        &serde_json::to_vec(&value).map_err(|_| invalid())?,
        timeout_ms,
    )?;
    if value["name"] != project.id
        || value["state_dir"]
            != project_stack_dir(candidate, &project.id)?
                .to_str()
                .ok_or_else(invalid)?
    {
        return Err(changed());
    }
    let services = value["services"].as_array().ok_or_else(failed)?;
    let mut seen = BTreeSet::new();
    for service in services {
        let name = service["id"].as_str().ok_or_else(failed)?;
        if !seen.insert(name) || !project.owner.services.iter().any(|s| s == name) {
            return Err(changed());
        }
    }
    if seen.len() != project.owner.services.len() {
        return Err(changed());
    }
    if restart {
        return project.owner.boot.clone().ok_or_else(changed);
    }
    value["boot_uuid"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 64)
        .map(String::from)
        .ok_or_else(changed)
}

/// An interrupted launch can remove its provisional record between the
/// unlocked ps and the VMM taking the stack lock in down. Only an unbound
/// start (or its retry) can lose a previously observed record this way.
/// A stop already acknowledged by the VMM is also safe to retry after a
/// lost checkout acknowledgement. Both cases require a fresh empty ps.
fn confirms_stop(
    id: &str,
    phase: Phase,
    boot: Option<&str>,
    before: &Status,
    result: &Value,
    after: &Status,
) -> bool {
    if !after.cleared() || result.get("stopped") != Some(&Value::Bool(true)) {
        return false;
    }
    if let Some(name) = result["name"].as_str() {
        return name == id && result["graceful"].is_boolean();
    }
    let provisional = matches!(phase, Phase::Starting | Phase::Stopping)
        && boot.is_none()
        && before.name.as_deref() == Some(id)
        && before.boot_uuid.is_none();
    (before.cleared() || provisional)
        && result
            == &json!({
                "name": null, "stopped": true, "was_running": false, "graceful": true,
                "containers_stopped": [], "forwards_stopped": [], "worker_pid": null, "proxy_pid": null
            })
}

/// Detach the optional advisory before checking the exact stop acknowledgement.
/// Never pass through arbitrary guest fields, or reconstruct a wait from exit
/// status, elapsed time, or a previous attempt. The caller only publishes the
/// result after the fresh empty status and durable idle transition.
fn take_kill_timeouts(
    result: &mut Value,
    before: &Status,
    services: &[String],
    completed: &[String],
    timeout_ms: u64,
) -> Vec<Value> {
    let Some(Value::Array(entries)) = result
        .as_object_mut()
        .and_then(|o| o.remove("killTimeouts"))
    else {
        return Vec::new();
    };
    let Some(stopped) = result["containers_stopped"].as_array() else {
        return Vec::new();
    };
    // A Direct project admits at most 32 services. Bound the cross-checks
    // even when a malformed subprocess reply repeats one identifier.
    if entries.len() > 32
        || stopped.len() > 32
        || services.len() > 32
        || !before.running
        || before.boot_uuid.as_deref().is_none_or(str::is_empty)
        || before.name.is_none()
        || result["name"].as_str() != before.name.as_deref()
        || result["was_running"] != true
        || !before
            .worker_pid
            .is_some_and(|pid| pid > 0 && result["worker_pid"] == pid)
    {
        return Vec::new();
    }

    let mut waits = BTreeMap::new();
    for entry in &entries {
        let Some(service) = entry["service"].as_str() else {
            continue;
        };
        if !(1..=64).contains(&service.len())
            || !service
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || services.iter().filter(|id| id.as_str() == service).count() != 1
            || completed.iter().any(|id| id == service)
            || stopped
                .iter()
                .filter(|id| id.as_str() == Some(service))
                .count()
                != 1
            || (before.agent_ready
                && !before
                    .containers
                    .iter()
                    .any(|c| c.id == service && matches!(c.state.as_str(), "running" | "frozen")))
        {
            continue;
        }
        let wait = entry["waitMs"]
            .as_u64()
            .filter(|ms| (1..=timeout_ms).contains(ms));
        // Ambiguous receipts never win by position in the reply.
        waits
            .entry(service)
            .and_modify(|v| *v = None)
            .or_insert(wait);
    }
    waits
        .into_iter()
        .filter_map(|(service, wait)| wait.map(|ms| json!({"service":service, "waitMs":ms})))
        .collect()
}

pub(super) fn stop(
    candidate: &Candidate,
    runtime: &DirectVmmRuntime,
    mut project: Enrollment,
    timeout_ms: u64,
) -> Result<Value, CandidateError> {
    let before = status(candidate, runtime, &project)?;
    if project.owner.phase == Phase::Idle {
        return report(&project, before);
    }
    let phase = project.owner.phase;
    project.owner.phase = Phase::Stopping;
    project.save()?;
    super::routes::withdraw(candidate, &project)?;
    let mut result = runtime
        .down(candidate, &project.id, timeout_ms)
        .map_err(closed)?;
    let after = status(candidate, runtime, &project)?;
    let kill_timeouts = take_kill_timeouts(
        &mut result,
        &before,
        &project.owner.services,
        &project.owner.completed,
        timeout_ms,
    );
    if !confirms_stop(
        &project.id,
        phase,
        project.owner.boot.as_deref(),
        &before,
        &result,
        &after,
    ) {
        return Err(changed());
    }
    project.owner.phase = Phase::Idle;
    project.owner.boot = None;
    project.save()?;
    let mut answer = report(&project, after)?;
    answer["graceful"] = result["graceful"].clone();
    if !kill_timeouts.is_empty() {
        answer["killTimeouts"] = Value::Array(kill_timeouts);
    }
    Ok(answer)
}

pub(super) fn query(
    candidate: &Candidate,
    runtime: &DirectVmmRuntime,
    project: &Enrollment,
    action: &str,
    req: &Request,
) -> Result<Value, CandidateError> {
    if project.owner.phase != Phase::Running
        || req.boot.is_none()
        || !status(candidate, runtime, project)?.ready()
    {
        return Err(changed());
    }
    let mut args = Vec::new();
    if let Some(service) = &req.service {
        if !project.owner.services.contains(service) {
            return Err(invalid());
        }
        args.extend(["--service".to_owned(), service.clone()]);
    }
    if action == "exec" {
        let argv = req
            .argv
            .as_ref()
            .filter(|a| !a.is_empty() && a.len() <= 128)
            .ok_or_else(invalid)?;
        if req.service.is_none() {
            return Err(invalid());
        }
        if req.environment.keys().any(|k| k.contains('=')) {
            return Err(invalid());
        }
        let env: Vec<_> = req
            .environment
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        let request = json!({"boot":req.boot,"argv":argv,"env":env,"workdir":req.workdir});
        args.extend([
            "--timeout-ms".to_owned(),
            req.timeout_ms.to_string(),
            "--max-output-bytes".to_owned(),
            "61440".to_owned(),
            "--request-stdin".to_owned(),
        ]);
        return invoke(
            candidate,
            runtime,
            project,
            action,
            &args,
            &serde_json::to_vec(&request).map_err(|_| invalid())?,
            req.timeout_ms,
        );
    } else {
        if let Some(tail) = req.tail {
            args.extend(["--tail".to_owned(), tail.to_string()]);
        }
        args.extend(["--max-bytes".to_owned(), "61440".to_owned()]);
    }
    invoke(
        candidate,
        runtime,
        project,
        action,
        &args,
        &[],
        req.timeout_ms,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hack_vmm::stack_runner::{StackDownOptions, stack_down, stack_ps};
    use std::{fs, os::unix::fs::DirBuilderExt};

    #[test]
    fn only_an_unconfirmed_service_start_gets_its_own_code() {
        use hack_vm_protocol::Error;
        use hack_vmm::{VmmError, stack_runner::SERVICE_START};
        let line = |context, source| format!("error: {}\n", VmmError::Protocol { context, source });
        // Built from the VMM's own types, so a change there fails here.
        let exact = line(SERVICE_START, Error::Invalid);
        let error = unconfirmed_service(exact.as_bytes()).unwrap();
        assert_eq!(error.code, "direct_service_unconfirmed");
        assert_ne!(error.code, changed().code);
        assert_ne!(error.code, failed().code);
        for other in [
            line(SERVICE_START, Error::Deadline),
            line(SERVICE_START, Error::Closed),
            line(SERVICE_START, Error::StaleHandle),
            line("restarting stack service container", Error::Invalid),
            line("starting stack TCP port forward", Error::Invalid),
            line("verifying guest architecture", Error::Invalid),
            format!("{exact}{exact}"),
            format!("private text\n{exact}"),
            exact.trim_end().to_owned(),
            exact.replace("Invalid", "Invalid private text"),
            String::new(),
        ] {
            assert!(unconfirmed_service(other.as_bytes()).is_none(), "{other}");
        }
    }

    #[test]
    fn down_advisories_are_bound_to_this_worker_and_stopped_services() {
        use hack_vmm::stack_runner::{StackDownReport, StackKillTimeout};

        let mut before: Status = serde_json::from_value(json!({
            "name":"project", "state_dir":"/state", "worker_pid":7, "running":true,
            "proxy_running":false, "agent_ready":true, "boot_uuid":"boot", "forwards":[],
            "containers":[]
        }))
        .unwrap();
        let services: Vec<_> = [
            "web",
            "db",
            "job",
            "exited",
            "not_stopped",
            "bad name",
            "dup",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let completed = ["job".to_owned()];
        for id in &services {
            before.containers.push(Container {
                id: id.clone(),
                pid: 1,
                state: match id.as_str() {
                    "exited" => "exited",
                    "db" => "frozen",
                    _ => "running",
                }
                .to_owned(),
                exit_code: 0,
                memory_current_bytes: 0,
            });
        }
        let reply = serde_json::to_value(StackDownReport {
            name: Some("project".to_owned()),
            worker_pid: Some(7),
            proxy_pid: None,
            stopped: true,
            graceful: true,
            was_running: true,
            forwards_stopped: vec![],
            containers_stopped: services
                .iter()
                .filter(|s| s.as_str() != "not_stopped")
                .cloned()
                .chain(["other".to_owned()])
                .collect(),
            kill_timeouts: services
                .iter()
                .cloned()
                .chain(["other".to_owned(), "dup".to_owned()])
                .map(|service| StackKillTimeout {
                    service,
                    wait_ms: 153,
                })
                .collect(),
        })
        .unwrap();
        let read =
            |result: &mut Value| take_kill_timeouts(result, &before, &services, &completed, 200);
        let mut result = reply.clone();
        assert_eq!(
            read(&mut result),
            vec![
                json!({"service":"db","waitMs":153}),
                json!({"service":"web","waitMs":153}),
            ]
        );
        assert!(read(&mut result).is_empty());
        for (key, bad) in [
            ("name", json!("other")),
            ("worker_pid", json!(8)),
            ("was_running", json!(false)),
            ("containers_stopped", json!(["web", "web"])),
            ("killTimeouts", json!("invalid")),
        ] {
            let mut result = reply.clone();
            result[key] = bad;
            assert!(read(&mut result).is_empty());
        }
        for bad in [
            json!(0),
            json!(-1),
            json!(201),
            json!(1.5),
            json!("125"),
            json!(null),
        ] {
            let mut result = reply.clone();
            result["killTimeouts"] = json!([{"service":"web","waitMs":bad}]);
            assert!(read(&mut result).is_empty());
        }
    }

    #[test]
    fn cancelled_launch_may_retire_between_observation_and_locked_down() {
        let state_dir = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "direct-stop-{}-{}",
            std::process::id(),
            crate::next_test_scratch()
        ));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&state_dir)
            .unwrap();
        // Use the VMM's actual lock-taking path after stack-up rolled back.
        let down = serde_json::to_value(
            stack_down(&StackDownOptions {
                state_dir: state_dir.clone(),
                timeout: Duration::from_secs(1),
            })
            .unwrap(),
        )
        .unwrap();
        let empty = serde_json::to_value(stack_ps(&state_dir).unwrap()).unwrap();
        fs::remove_dir_all(&state_dir).unwrap();
        let after: Status = serde_json::from_value(empty.clone()).unwrap();
        let mut starting: Status = serde_json::from_value(empty).unwrap();
        starting.name = Some("project".into());
        starting.running = true;
        starting.worker_pid = Some(6);
        fn check(
            phase: Phase,
            boot: Option<&str>,
            before: &Status,
            result: &Value,
            after: &Status,
        ) -> bool {
            confirms_stop("project", phase, boot, before, result, after)
        }
        assert!(down.get("killTimeouts").is_none());
        let mut stale = down.clone();
        stale["killTimeouts"] = json!([{"service":"db", "waitMs":10}]);
        assert!(take_kill_timeouts(&mut stale, &after, &["db".into()], &[], 100).is_empty());
        assert_eq!(stale, down);
        for phase in [Phase::Starting, Phase::Stopping] {
            assert!(check(phase, None, &starting, &down, &after));
            assert!(!check(phase, Some("boot"), &starting, &down, &after));
            assert!(!check(phase, None, &starting, &down, &starting));
        }
        assert!(!check(Phase::Running, None, &starting, &down, &after));
        assert!(check(Phase::Stopping, Some("boot"), &after, &down, &after));
        for (key, value) in [
            ("name", json!("other")),
            ("stopped", json!(false)),
            ("was_running", json!(true)),
            ("graceful", json!(false)),
            ("worker_pid", json!(7)),
            ("proxy_pid", json!(8)),
            ("containers_stopped", json!(["db"])),
            ("forwards_stopped", json!([80])),
        ] {
            let mut bad = down.clone();
            bad[key] = value;
            assert!(
                !check(Phase::Starting, None, &starting, &bad, &after),
                "{key}"
            );
            assert!(!check(Phase::Stopping, None, &after, &bad, &after), "{key}");
        }
        let mut partial = down.clone();
        partial.as_object_mut().unwrap().remove("name");
        assert!(!check(Phase::Starting, None, &starting, &partial, &after));
        starting.boot_uuid = Some("boot".into());
        assert!(!check(Phase::Starting, None, &starting, &down, &after));
        let mut named = down.clone();
        named["name"] = json!("project");
        named["graceful"] = json!(false);
        assert!(check(
            Phase::Running,
            Some("boot"),
            &starting,
            &named,
            &after
        ));
        starting.boot_uuid = None;
        starting.name = Some("other".into());
        assert!(!check(Phase::Starting, None, &starting, &down, &after));
    }
}
