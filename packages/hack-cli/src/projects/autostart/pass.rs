//! Decide which login projects may run before touching the engine.
//! Once progress is visible, no failure can fall through to another CLI.
mod dispatch;
mod outcome;
mod service;
mod state;
use super::{Global, Listing, change, model::Model, trust};
use crate::{
    cli::{Invocation, finite_number},
    inputs, output,
    process::{self, QuitSignals, interrupted_exit},
    project::{
        registration::{self, Edit},
        registry,
    },
    saved::Directory,
    settings,
};
use outcome::Outcome;
use serde_json::{Value, json};
use service::Service;
use state::Run;
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicUsize,
    time::Duration,
};
use trust::policy;

fn pending(data: &Value, boot: &str) -> Option<Vec<usize>> {
    let global = Global::read(data)?;
    if global.paused {
        return Some(Vec::new());
    }
    let mut ids = BTreeSet::new();
    let mut work = Vec::new();
    for (i, (row, name)) in registry::entries(data).enumerate() {
        let id = row["id"].as_str()?;
        if !ids.insert(id) {
            return None;
        }
        if let Some(marker) = row.get("autostart")
            && change::valid_marker(marker)
            && marker["paused"] == false
            && marker["lastAttemptBootId"] != boot
            && row.get("autostartRequiresReview").is_none()
        {
            if !(1..=128).contains(&id.encode_utf16().count()) {
                return None;
            }
            work.push((i, name, id));
        }
    }
    if work.len() > 1000 {
        return None;
    }
    work.sort_by(|a, b| output::locale_cmp(&a.1, &b.1).then_with(|| output::locale_cmp(a.2, b.2)));
    Some(work.into_iter().map(|item| item.0).collect())
}

struct Plan {
    data: Value,
    jobs: Vec<Value>,
    changed: bool,
}

fn prepare(mut data: Value, root: &Path, home: &Path, signal: &AtomicUsize) -> Option<Plan> {
    let global = Global::read(&data)?;
    let boot = if !global.paused
        && registry::entries(&data).any(|(row, _)| row.get("autostart").is_some())
    {
        trust::boot(signal)
    } else {
        None
    };
    let id = boot.as_deref().unwrap_or("unavailable");
    let work = pending(&data, id)?;
    let mut jobs = Vec::new();
    if work.is_empty() {
        let changed = global.login_run.in_progress;
        if changed {
            let run = &mut data["autostartGlobal"]["loginRun"];
            run["inProgress"] = json!(false);
            run["waitingForEngine"] = json!(false);
            run["pending"] = json!([]);
        }
        return Some(Plan {
            data,
            jobs,
            changed,
        });
    }
    let common = trust::refusal(home, signal)
        .or_else(|| boot.is_none().then_some("boot_identity_unavailable"));
    let start = output::now();
    let mut failed = Vec::new();
    let mut queue = Vec::new();
    for i in work {
        let row = &mut data["projects"][i];
        if let Some(reason) = common.or_else(|| policy::project(row, root, signal).err()) {
            if !policy::manual(reason) {
                failed.push(row["id"].clone())
            }
            row["autostart"]["lastResult"] =
                json!({"status":"skipped","reason":reason,"at":output::now()});
        } else {
            queue.push(row["id"].clone());
            jobs.push(row.clone());
        }
    }
    if data.get("autostartGlobal").is_none() {
        data["autostartGlobal"] = json!({"paused":false})
    }
    data["autostartGlobal"]["loginRun"] = json!({
        "runId":process::uuid().ok()?,"bootId":id,"inProgress":!jobs.is_empty(),"waitingForEngine":!jobs.is_empty(),
        "startedAt":start,"pending":queue,"started":[],"failed":failed
    });
    Some(Plan {
        data,
        jobs,
        changed: true,
    })
}

fn execute(
    service: &Service<'_>,
    directory: &Directory,
    plan: Plan,
    timeout: Duration,
) -> Option<(Value, bool)> {
    if plan.jobs.is_empty() {
        return Some((plan.data, false));
    }
    let record = &plan.data["autostartGlobal"]["loginRun"];
    let run = Run {
        root: service.root,
        directory,
        signal: service.signal,
        id: record["runId"].as_str()?,
        boot: record["bootId"].as_str()?,
    };
    let waiting = dispatch::execute(service, &run, &plan.jobs, timeout);
    let result = run.finish(waiting.unwrap_or(false))?;
    waiting.map(|_| result)
}

#[cfg(target_os = "linux")]
pub(crate) fn account_home() -> Option<PathBuf> {
    service::account().map(|(_, _, home)| home)
}
pub(crate) fn login_pass(root: &Path, signal: &AtomicUsize) -> Option<bool> {
    let (_, _, user_home) = service::account()?;
    let expected = user_home.join(".hack");
    if root != expected
        || !user_home.is_absolute()
        || Path::new(&settings::var("HOME")?) != user_home
        || root.canonicalize().ok()? != expected
    {
        return None;
    }
    let config = inputs::document(&root.join("hack.config.json"))?;
    let wait = crate::config::login_wait(config.as_deref())?;
    let (_, waiting) = pass(root, signal, Duration::from_millis(wait), true)?;
    Some(waiting)
}

fn pass(
    root: &Path,
    signal: &AtomicUsize,
    timeout: Duration,
    login: bool,
) -> Option<(Value, bool)> {
    if inputs::absent(&root.join("projects.json")) {
        return Some((Value::Null, false));
    }
    let directory = registration::directory(root, false)?;
    let home = PathBuf::from(settings::var("HOME")?);
    // The inventory sampler may refresh this same registry during preflight.
    // Recompute only before publishing the first record. Never repeat a dispatch.
    for _ in 0..3 {
        let before = Edit::wait(root, &directory, signal)?.data.clone();
        let plan = prepare(before.clone(), root, &home, signal)?;
        if !plan.changed {
            return Some((plan.data, false));
        }
        let service = if plan.jobs.is_empty() {
            None
        } else {
            Some(Service::new(&home, root, signal, login)?)
        };
        {
            let mut edit = Edit::wait(root, &directory, signal)?;
            if edit.data != before {
                continue;
            }
            edit.data.clone_from(&plan.data);
            edit.publish(|| interrupted_exit(signal).is_none()).ok()?;
        }
        if let Some(service) = service {
            return execute(&service, &directory, plan, timeout);
        }
        return Some((plan.data, false));
    }
    None
}

fn show(json: bool, data: &Value, waiting: bool) -> io::Result<ExitCode> {
    let Some(mut view) = Listing::new(data, "run", None) else {
        return failure(json);
    };
    view.waiting_for_engine = Some(waiting);
    if json {
        output::result(view)?
    } else if waiting {
        output::text(
            "Autostart is waiting for the engine; no project start was claimed. Retry with: hack autostart run --no-interactive",
        )?
    } else {
        output::text(
            "Autostart pass finished. Already attempted projects were not replayed; use hack up -d for manual recovery.",
        )?
    }
    Ok(ExitCode::SUCCESS)
}
fn failure(json: bool) -> io::Result<ExitCode> {
    output::failure(
        json,
        "E_CONFIG_INVALID",
        "Could not safely complete the login pass. Check hack autostart list before retrying.",
    )
}

pub fn run(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["engine-wait-ms", "json", "no-interactive"]) {
        return None;
    }
    let json = cmd.flag("json");
    if let Some(limit) = cmd.value("engine-wait-ms")
        && !finite_number(limit)
            .is_some_and(|n| (1.0..=3_600_000.0).contains(&n) && n.fract() == 0.0)
    {
        return Some(output::usage(
            json,
            &cmd.path,
            "--engine-wait-ms must be an integer from 1 to 3600000.",
        ));
    }
    let root = registration::home()?;
    if root != settings::home()? {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;

    let ms = cmd
        .value("engine-wait-ms")
        .and_then(finite_number)
        .unwrap_or(600_000.0);
    let result = pass(&root, signal, Duration::from_millis(ms as u64), false);
    if interrupted_exit(signal).is_some() {
        return Some(Ok(ExitCode::FAILURE));
    }
    Some(match result {
        Some((data, waiting)) => show(json, &data, waiting),
        None => failure(json),
    })
}
