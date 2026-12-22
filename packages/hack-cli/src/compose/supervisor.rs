//! Observe persistent lifecycle processes through their installed owner.
//! A journal PID is not proof that a process is alive or safe to signal.
mod launch;
use crate::{
    process::Task,
    saved::{Directory, Record},
    settings,
};
use hack_lifecycle_supervisor::{
    VERSION,
    protocol::{self, Control, Receipt, State},
};
pub(super) use launch::{launch, preflight};
use serde_json::Value;
use std::{
    collections::HashSet,
    env, fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(crate) fn name(state: &State) -> &str {
    state.display_name.as_deref().unwrap_or(&state.name)
}

fn checked(receipt: &Receipt, token: &str) -> Option<()> {
    let mut seen = HashSet::new();
    if receipt.version != 1 || receipt.supervisor_pid > i32::MAX as u32 {
        return None;
    }
    for state in &receipt.processes {
        if state.version != 1
            || state.owner_token != token
            || state.guard_pid <= 1
            || state.process_group_id != state.guard_pid
            || state.guard_start_time == 0
            || state.boot_id.is_empty()
            || state.uid != unsafe { libc::getuid() }
            || !protocol::valid_name(&state.name)
            || name(state).trim().is_empty()
            || !seen.insert(name(state))
        {
            return None;
        }
    }
    for observed in receipt
        .live_process_names
        .iter()
        .chain(&receipt.unknown_process_names)
    {
        if !seen.remove(observed.as_str()) {
            return None;
        }
    }
    Some(())
}

fn reply(buf: &[u8], token: &str) -> Option<Receipt> {
    let n = u32::from_be_bytes(buf.get(..4)?.try_into().ok()?) as usize;
    if n > protocol::LIMIT || n + 4 != buf.len() {
        return None;
    }
    let result: Receipt = serde_json::from_slice(&buf[4..]).ok()?;
    checked(&result, token)?;
    Some(result)
}

fn frame(value: &impl serde::Serialize) -> Option<Zeroizing<Vec<u8>>> {
    let mut out = Zeroizing::new(vec![0; 4]);
    serde_json::to_writer(&mut *out, value).ok()?;
    let size = out.len() - 4;
    if size > protocol::LIMIT {
        return None;
    }
    out[..4].copy_from_slice(&(size as u32).to_be_bytes());
    Some(out)
}

fn binary() -> Option<PathBuf> {
    let me = env::current_exe().ok()?.canonicalize().ok()?;
    let sibling = me.with_file_name("hack-lifecycle-supervisor");
    let meta = fs::symlink_metadata(&sibling).ok()?;
    let current = fs::metadata(me).ok()?;
    (meta.is_file()
        && meta.mode() & 0o111 != 0
        && meta.mode() & 0o022 == 0
        && (meta.dev(), meta.ino()) != (current.dev(), current.ino()))
        .then_some(sibling)
}

fn command(file: &Path, verb: &str) -> Command {
    let mut command = Command::new(file);
    command.env_clear().current_dir("/").arg(verb);
    command
}

fn matching(file: &Path, signal: &AtomicUsize) -> Option<()> {
    let version = Task::capture_bounded(
        &mut command(file, "--version"),
        &[],
        signal,
        Duration::from_secs(2),
        4096,
        4096,
    )
    .ok()?;
    (version.status.success() && std::str::from_utf8(&version.stdout).ok()?.trim() == VERSION)
        .then_some(())
}

pub(super) fn root(dir: &Path, entry: &Value) -> Option<PathBuf> {
    let key = super::resource::digest(&[dir.to_str()?, entry["composeProject"].as_str()?])?;
    let root = match entry.get("supervisorRoot") {
        Some(v) => PathBuf::from(v.as_str()?),
        None => settings::home()?.join("lifecycle-supervisors").join(&key),
    };
    if !root.is_absolute()
        || root.starts_with(dir.parent()?)
        || root.file_name()?.to_str()? != key
        || root.parent()?.file_name()? != "lifecycle-supervisors"
    {
        return None;
    }
    Some(root)
}

pub(crate) fn observe(dir: &Path, entry: &Value, signal: &AtomicUsize) -> Option<Receipt> {
    control(dir, entry, signal, "status", || Some(()))
}

pub(super) fn stop(
    dir: &Path,
    entry: &Value,
    signal: &AtomicUsize,
    current: impl Fn() -> Option<()>,
) -> Option<()> {
    let stopped = control(dir, entry, signal, "stop", current)?;
    (stopped.live_process_names.is_empty() && stopped.unknown_process_names.is_empty())
        .then_some(())
}

fn control(
    dir: &Path,
    entry: &Value,
    signal: &AtomicUsize,
    verb: &str,
    current: impl Fn() -> Option<()>,
) -> Option<Receipt> {
    let outcome = if verb == "stop" {
        "stopped"
    } else {
        "observed"
    };
    let token = entry["ownershipToken"].as_str()?;
    if token.trim().is_empty()
        || entry["backend"] != "supervisor"
        || signal.load(Ordering::Relaxed) != 0
    {
        return None;
    }
    let dir = dir.canonicalize().ok()?;
    let journal = dir.join(".internal/lifecycle");
    let held = Directory::hold(&journal, false)?;
    let record = Record::read(&journal.join("state.json"), 1024 * 1024)?;
    let state = hack_config_compiler::read_document(record.contents()).ok()?;
    if !state["entries"].as_array()?.contains(entry) {
        return None;
    }
    let root = root(&dir, entry)?;
    protocol::validate_control(1, &root, token).ok()?;
    if entry["supervisorLaunchAttempted"] == false
        && entry.get("supervisorPid").is_none()
        && entry["processes"].as_array()?.is_empty()
    {
        record.unchanged()?;
        held.check()?;
        return Some(Receipt {
            version: 1,
            supervisor_pid: 0,
            outcome: outcome.into(),
            processes: vec![],
            live_process_names: vec![],
            unknown_process_names: vec![],
            reason: None,
        });
    }
    let owner = Directory::hold(&root, true)?;
    let file = binary()?;
    matching(&file, signal)?;
    let request = frame(&Control {
        version: 1,
        root,
        owner_token: token.to_owned(),
    })?;
    let check = || {
        current()?;
        held.check()?;
        record.unchanged()?;
        owner.check()
    };
    // The supervisor may have finished signalling before it could
    // establish absence. Retry only a typed, pending stop result. This
    // loop never sends a command, nor an operation for another owner.
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut pause = Duration::from_millis(50);
    loop {
        check()?;
        let result = Task::capture_bounded(
            &mut command(&file, verb),
            &request,
            signal,
            deadline.checked_duration_since(Instant::now())?,
            protocol::LIMIT + 4,
            4096,
        )
        .ok()?;
        check()?;
        let receipt = reply(&result.stdout, token)?;
        let ok = result.status.success() && receipt.reason.is_none() && receipt.outcome == outcome;
        let done =
            receipt.live_process_names.is_empty() && receipt.unknown_process_names.is_empty();
        let remaining = deadline.checked_duration_since(Instant::now())?;
        if ok && (verb != "stop" || done) {
            return Some(receipt);
        }
        let pending = receipt.outcome == "unknown"
            && matches!(
                receipt.reason.as_deref(),
                Some(
                    "stop-incomplete"
                        | "stop-lock-wait-expired"
                        | "receipt-read-failed"
                        | "io-error"
                )
            );
        if verb != "stop" || (!ok && !pending) {
            return None;
        }
        let until = Instant::now() + pause.min(remaining);
        while let Some(delay) = until.checked_duration_since(Instant::now()) {
            if signal.load(Ordering::Relaxed) != 0 {
                return None;
            }
            std::thread::sleep(delay.min(Duration::from_millis(40)));
        }
        pause = (pause * 2).min(Duration::from_secs(1));
    }
}
