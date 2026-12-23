use super::{Outcome, Run, Service, policy, trust};
use crate::process::{Kind, Task, interrupted_exit};
use serde_json::Value;
use std::{
    sync::{atomic::AtomicUsize, mpsc},
    thread,
    time::{Duration, Instant},
};

fn pause(signal: &AtomicUsize, time: Duration) {
    let until = Instant::now() + time;
    while interrupted_exit(signal).is_none() {
        let Some(left) = until.checked_duration_since(Instant::now()) else {
            break;
        };
        thread::sleep(left.min(Duration::from_millis(25)))
    }
}
fn engine(service: &Service<'_>, run: &Run<'_>, timeout: Duration) -> Option<bool> {
    let end = Instant::now() + timeout;
    let mut wait = Duration::from_secs(2);
    while run.active_run()? {
        if Instant::now() >= end {
            break;
        };
        if trust::refusal(service.home, service.signal).is_some() {
            return None;
        }
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if service.ready(remaining) {
            return Some(true);
        }
        pause(
            service.signal,
            wait.min(end.saturating_duration_since(Instant::now())),
        );
        wait = (wait * 2).min(Duration::from_secs(30));
    }
    Some(false)
}

fn running(service: &Service<'_>, model: &super::Model) -> Option<bool> {
    let mut list = service.command("docker");
    list.args([
        "ps",
        "-a",
        "--filter",
        &format!("label=com.docker.compose.project={}", model.name),
        "--filter",
        "label=com.docker.compose.oneoff=False",
        "--format",
        "{{.ID}}",
    ]);
    let out = service.capture(&mut list, Duration::from_secs(5)).ok()?;
    out.status.success().then_some(())?;
    let ids = std::str::from_utf8(&out.stdout)
        .ok()?
        .split_whitespace()
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return Some(false);
    }
    if ids
        .iter()
        .any(|id| !(12..=64).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return None;
    }
    let mut inspect = service.command("docker");
    inspect.args(["inspect","--format",r#"{{index .Config.Labels "com.docker.compose.service"}}|{{.State.Status}}|{{.State.ExitCode}}"#]).args(ids);
    let out = service.capture(&mut inspect, Duration::from_secs(5)).ok()?;
    out.status.success().then_some(())?;
    model.running(std::str::from_utf8(&out.stdout).ok()?)
}

fn begin(service: &Service<'_>, run: &Run<'_>, project: &Value) -> Result<Option<Task>, Outcome> {
    let check = || {
        run.wanted(project).map_err(Outcome::skipped)?;
        if let Some(r) = trust::refusal(service.home, service.signal) {
            return Err(Outcome::skipped(r));
        }
        policy::project(project, run.root, service.signal).map_err(Outcome::skipped)
    };
    if let Some(model) = check()?
        && project["autostart"]["branch"].is_null()
    {
        let live = running(service, &model).ok_or_else(|| Outcome::skipped("runtime_unknown"))?;
        if check()?.as_ref() != Some(&model) {
            return Err(Outcome::skipped("target_changed"));
        }
        if live {
            return Ok(None);
        }
    }
    let mut cmd = service
        .up(project)
        .ok_or_else(|| Outcome::failed("start_failed"))?;
    run.wanted(project).map_err(Outcome::skipped)?;
    let mut task =
        Task::start(&mut cmd, Kind::Capture).map_err(|_| Outcome::failed("start_failed"))?;
    task.sweep_on_exit();
    Ok(Some(task))
}

// Always wake the dispatcher when a worker leaves its slot, including
// during unwinding. The dispatcher holds a sender to queue more work.
struct Slot {
    complete: mpsc::Sender<bool>,
    recorded: bool,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let _ = self.complete.send(self.recorded);
    }
}

fn dispatch(
    service: &Service<'_>,
    run: &Run<'_>,
    jobs: &[Value],
    route_failed: bool,
) -> Option<()> {
    // The two workers can overlap launches, but each project must finish
    // discovery and spawn (or decline) before the next stagger starts.
    thread::scope(|scope| {
        let (send, done) = mpsc::channel();
        let mut active = 0;
        let mut prior = None::<Instant>;
        let mut ok = true;
        for job in jobs {
            if active == 2 {
                ok &= done.recv().ok()?;
                active -= 1;
            }
            if !ok || !run.active_run()? {
                break;
            }
            if let Some(at) = prior {
                pause(
                    service.signal,
                    Duration::from_millis(500).saturating_sub(at.elapsed()),
                )
            }
            if !run.claim(job)? {
                continue;
            }
            let launch = if route_failed {
                Err(Outcome::skipped("routing_failed"))
            } else {
                begin(service, run, job)
            };
            prior = Some(Instant::now());
            match launch {
                Ok(Some(task)) => {
                    let mut slot = Slot {
                        complete: send.clone(),
                        recorded: false,
                    };
                    scope.spawn(move || {
                        let result =
                            task.wait_stdout(service.signal, Duration::from_secs(120), 64 * 1024);
                        slot.recorded = run.record(job, Outcome::child(result)).is_some();
                        drop(slot);
                    });
                    active += 1;
                }
                Ok(None) => run.record(job, Outcome::LIVE)?,
                Err(outcome) => run.record(job, outcome)?,
            }
        }
        drop(send);
        for _ in 0..active {
            ok &= done.recv().ok()?
        }
        ok.then_some(())
    })
}

pub(super) fn execute(
    service: &Service<'_>,
    run: &Run<'_>,
    jobs: &[Value],
    timeout: Duration,
) -> Option<bool> {
    if !engine(service, run, timeout)? {
        return run.active_run();
    }
    if !run.ready()? {
        return Some(false);
    }
    let routing = service.root.join("caddy/docker-compose.yml");
    let failure = routing.exists() && run.active_run()? && !service.routing();
    dispatch(service, run, jobs, failure)?;
    Some(false)
}
