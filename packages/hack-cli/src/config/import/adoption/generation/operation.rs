//! Record the exact operation and service set before crossing the Docker
//! boundary. An uncertain exit keeps that intent for explicit recovery.
use super::*;
use crate::process::{
    check::{Failure, quiet},
    tool,
};
use std::{os::unix::process::ExitStatusExt, time::Duration};
use wire::Pending;

pub(super) fn timeout() -> Option<Duration> {
    let value = match std::env::var_os("HACK_COMPOSE_STARTUP_TIMEOUT_MS") {
        None => 90_000,
        Some(s) => {
            let s = s.to_str()?;
            if !s.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            s.parse::<u64>().ok()?
        }
    };
    (1000..=3_600_000)
        .contains(&value)
        .then(|| Duration::from_millis(value))
}
fn original_files(saved: &Saved) -> Answer<()> {
    if !absent(&saved.meta.root.join(".hack/hack.project.json")) {
        return Err(CHANGED);
    }
    saved.originals(false, true).ok_or(CHANGED)
}
pub(super) fn admissible(states: &BTreeMap<String, runtime::State>) -> bool {
    states.values().all(|s| {
        !s.paused
            && s.running == (s.status == "running")
            && matches!(s.status.as_str(), "created" | "exited" | "running")
    })
}
pub(super) fn invoke<'a>(
    store: &Store,
    operation: &str,
    containers: impl Iterator<Item = &'a proof::Container>,
    limit: Duration,
) -> Answer<u8> {
    let mut cmd = tool("docker");
    cmd.current_dir(store.root).args(["container", operation]);
    for container in containers {
        cmd.arg(&container.id);
    }
    store.check().ok_or(CHANGED)?;
    match quiet(&cmd, store.signal, limit) {
        Ok(status) => Ok(status
            .code()
            .or_else(|| status.signal().map(|s| 128 + s))
            .unwrap_or(1) as u8),
        Err(Failure::Timeout) => Ok(124),
        Err(_) => Err(INVALID),
    }
}
pub(super) fn stop(
    store: &mut Store,
    saved: &Saved,
    plan: &Plan,
    limit: Duration,
    recover: bool,
) -> Answer<u8> {
    if store.current.publication.is_some() {
        return Err(BUSY);
    }
    let observed = saved.observe(store, plan).ok_or(CHANGED)?;
    original_files(saved)?;
    if !compiled(&plan.candidate) {
        return Err(UNSUPPORTED);
    }
    let pending = Pending {
        generation: store.current.prepared.clone().ok_or(INVALID)?,
        operation: "stop".into(),
        services: observed.containers.keys().cloned().collect(),
    };
    if pending.services.is_empty()
        || pending.services.len() > 1024
        || pending.services.iter().any(|s| s.len() > 128)
    {
        return Err(UNSUPPORTED);
    }
    if recover {
        if store.current.pending.as_ref() != Some(&pending) {
            return Err(INVALID);
        }
    } else if store.current.pending.is_some() {
        return Err(BUSY);
    }
    let states = runtime::states(&observed, store.signal).ok_or(INVALID)?;
    if !admissible(&states) {
        return Err(UNSUPPORTED);
    }
    if !recover {
        let mut next = store.current.clone();
        next.pending = Some(pending);
        store
            .save(next, || saved.originals(false, true))
            .ok_or(CHANGED)?;
    }
    let proof = saved.observe(store, plan).ok_or(CHANGED)?;
    original_files(saved)?;
    let code = invoke(store, "stop", proof.containers.values(), limit)?;
    let proof = saved.observe(store, plan).ok_or(CHANGED)?;
    original_files(saved)?;
    let states = runtime::states(&proof, store.signal).ok_or(INVALID)?;
    if code != 0 {
        return Ok(code);
    }
    if !admissible(&states) || states.values().any(|s| s.running) {
        return Err(CHANGED);
    }
    let mut next = store.current.clone();
    next.pending = None;
    store
        .save(next, || saved.originals(false, true))
        .ok_or(CHANGED)?;
    Ok(0)
}
