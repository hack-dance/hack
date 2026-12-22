//! A single detached writer owns a single unreaped client. Keep output
//! draining while stopping the group. Guest cleanup has a separate result.
use super::{
    Journal,
    capture::Capture,
    channel::Input,
    route::Launch,
    writer::{Payload, Writer},
};
use crate::{
    host::processes::Snapshot,
    inputs, output,
    process::{Kind, Task},
};
use serde_json::{Value, json};
use std::{
    io,
    os::unix::process::ExitStatusExt,
    process::ExitStatus,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

pub(super) struct Signals {
    stop: Arc<AtomicBool>,
    ids: Vec<signal_hook::SigId>,
}
impl Signals {
    pub fn new() -> io::Result<Self> {
        let mut signals = Self {
            stop: Arc::default(),
            ids: vec![],
        };
        for sig in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
            let flag = if sig == libc::SIGTERM {
                signals.stop.clone()
            } else {
                Arc::default()
            };
            signals.ids.push(signal_hook::flag::register(sig, flag)?);
        }
        Ok(signals)
    }
    fn requested(&self, journal: &Journal) -> bool {
        self.stop.load(Ordering::Relaxed) || !inputs::absent(&journal.path.join("cancel.json"))
    }
}
impl Drop for Signals {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

fn terminal(journal: &Journal, writer: &mut Writer<'_>, mut payload: Payload) -> io::Result<()> {
    payload.insert(
        "suppressed".into(),
        (journal.meta.capture == "metadata").into(),
    );
    writer.write("command.ended", payload)?;
    journal.dir.unlink(c"reserve");
    Ok(())
}
pub(super) fn early(
    journal: &Journal,
    writer: &mut Writer<'_>,
    outcome: &str,
    reason: &str,
) -> io::Result<()> {
    terminal(
        journal,
        writer,
        [
            ("durationMs".into(), 0.into()),
            ("exitCode".into(), Value::Null),
            ("signal".into(), Value::Null),
            ("truncated".into(), false.into()),
            ("outcome".into(), outcome.into()),
            ("reason".into(), reason.into()),
        ]
        .into(),
    )
}

fn owner(journal: &Journal) -> io::Result<()> {
    let pid = std::process::id();
    let table =
        Snapshot::commands(Some(&[pid]), &AtomicUsize::new(0)).ok_or(io::ErrorKind::InvalidData)?;
    let row = table.get(pid).ok_or(io::ErrorKind::InvalidData)?;
    // SAFETY: query our own session. A worker cannot join the caller's group.
    if unsafe { libc::getsid(0) } != pid as i32 || row.group != pid {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let data =
        json!({"pid":pid,"birth":row.birth,"processGroupId":pid,"sessionId":pid,"newSession":true});
    journal
        .dir
        .create_record(c"owner.json", &serde_json::to_vec(&data)?, || {
            journal.current()
        })
}
fn child(journal: &Journal, task: &Task) -> io::Result<()> {
    let pid = task.id();
    let mut birth = "unobserved".to_owned();
    for _ in 0..3 {
        if task.finished()? {
            birth = "exited-before-observation".into();
            break;
        }
        if let Some(table) = Snapshot::commands(Some(&[pid]), &AtomicUsize::new(0))
            && let Some(row) = table.get(pid)
            && row.group == pid
        {
            birth = row.birth.clone();
            break;
        }
        std::thread::sleep(Duration::from_millis(50))
    }
    let data = json!({"pid":pid,"birth":birth,"processGroupId":pid});
    journal
        .dir
        .create_record(c"child.json", &serde_json::to_vec(&data)?, || {
            journal.current()
        })
}

fn mark(journal: &Journal) {
    let _ = journal
        .dir
        .create_record(c"stopping", output::now().as_bytes(), || journal.current());
}
fn label(status: ExitStatus) -> Value {
    status
        .signal()
        .map(|sig| {
            signal_hook::low_level::signal_name(sig)
                .map(String::from)
                .unwrap_or_else(|| sig.to_string())
        })
        .into()
}

fn monitor(
    journal: &Journal,
    writer: &mut Writer<'_>,
    task: &mut Task,
    capture: &mut Capture,
    signal: &Signals,
    begin: Instant,
) -> io::Result<Payload> {
    child(journal, task)?;
    capture.record(
        writer,
        "command.started",
        [
            ("pid".into(), task.id().into()),
            ("processGroupId".into(), task.id().into()),
        ]
        .into(),
    )?;
    let timeout = Duration::from_millis(journal.meta.timeout_ms as u64);
    let mut stopping = None;
    let mut force = None;
    let status = loop {
        let result = task.poll_stream(|err, bytes| {
            capture.take(err, bytes);
            Ok(())
        })?;
        let running = result.is_none() && !task.finished()?;
        if running && stopping.is_none() {
            if begin.elapsed() >= timeout {
                stopping = Some("timed_out")
            } else if signal.requested(journal) {
                stopping = Some("cancelled")
            }
            if stopping.is_some() {
                mark(journal);
                task.stop_and_sweep();
                force = Some(Instant::now() + Duration::from_secs(2));
            }
        }
        if force.is_some_and(|t| Instant::now() >= t) {
            task.signal_owned_group(libc::SIGKILL);
            force = None;
        }
        capture.poll(writer, running && stopping.is_none())?;
        if let Some(status) = result {
            break status;
        }
    };
    mark(journal);
    let late = stopping.is_none() && !status.success() && signal.requested(journal);
    let outcome = if late {
        "cancelled"
    } else {
        stopping.unwrap_or(if status.success() {
            "succeeded"
        } else {
            "failed"
        })
    };
    let mut payload = Payload::from([
        ("outcome".into(), outcome.into()),
        ("exitCode".into(), status.code().into()),
        ("signal".into(), label(status)),
    ]);
    if late {
        payload.insert("descendants".into(), "not_confirmed".into());
    }
    Ok(payload)
}

pub(super) fn run(
    journal: &Journal,
    launch: &Launch,
    input: &Input,
    signal: &Signals,
) -> io::Result<()> {
    let lock = journal.recovery_lock(&AtomicUsize::new(0))?;
    let events = journal.reconcile()?;
    if events.len() != 1
        || events[0].kind != "command.accepted"
        || journal.owner() != Some(None)
        || journal.child() != Some(None)
        || !inputs::absent(&journal.path.join("spawning.json"))
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut writer = Writer::new(journal, &events)?;
    let mut capture = Capture::open(journal, &input.redact)?;
    owner(journal)?;
    let begin = Instant::now();
    if signal.requested(journal) {
        return early(journal, &mut writer, "cancelled", "cancelled_before_start");
    }
    let record = json!({"at":output::now()});
    journal
        .dir
        .create_record(c"spawning.json", &serde_json::to_vec(&record)?, || {
            journal.current()
        })?;
    let child = launch.child(&input.env, &journal.meta.backend);
    if signal.requested(journal) {
        return early(journal, &mut writer, "cancelled", "cancelled_before_start");
    }
    let Some((mut task, confirmation)) = child.and_then(|mut child| {
        let task = Task::with_input(&mut child.command, Kind::Follow, child.stdin).ok()?;
        Some((task, child.confirmation))
    }) else {
        return early(journal, &mut writer, "failed", "spawn_failed");
    };
    drop(lock);
    let result = monitor(journal, &mut writer, &mut task, &mut capture, signal, begin);
    let mut payload = match result {
        Ok(data) => data,
        Err(_) => {
            let running = task.exit_status().is_none();
            mark(journal);
            task.signal_owned_group(libc::SIGKILL);
            Payload::from([
                ("outcome".into(), "unknown".into()),
                ("reason".into(), "supervisor_error".into()),
                ("exitCode".into(), Value::Null),
                ("signal".into(), Value::Null),
                ("stoppedBySupervisor".into(), running.into()),
                ("detail".into(), "Error".into()),
            ])
        }
    };
    drop(task);
    capture.finish(&mut payload);
    if let Some(confirmation) = confirmation {
        let ended = matches!(
            payload.get("outcome").and_then(Value::as_str),
            Some("succeeded" | "failed")
        );
        if !ended || !confirmation.received() {
            payload.insert("containerProcess".into(), "not_confirmed".into());
            if payload.get("outcome").and_then(Value::as_str) == Some("succeeded") {
                payload.insert("outcome".into(), "unknown".into());
            }
        }
    } else {
        payload.insert("containerProcess".into(), launch.stop(&input.env).into());
    }
    payload.shift_insert(
        0,
        "durationMs".into(),
        (begin.elapsed().as_millis() as u64).into(),
    );
    terminal(journal, &mut writer, payload)
}
