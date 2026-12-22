//! Idle and start capacity describe the shared pool only. A live pool
//! skips the probe, even if status could not establish its users.
use super::*;
use crate::{
    launcher::quote,
    native::admission::{self, bytes, observed, required},
};
use std::time::Duration;

fn running(status: &Value) -> bool {
    status["phase"] == "running" && status["process_alive"] == true
}

fn memory(resident: Option<u64>, guest: Option<u64>) -> String {
    let amount = match (resident, guest) {
        (Some(n), _) if n >= 1 << 30 => {
            let tenths = (n * 10 + (1 << 29)) >> 30;
            format!("{}.{:01} GiB", tenths / 10, tenths % 10)
        }
        (Some(n), _) => format!("{} MiB", (n + (1 << 19)) >> 20),
        (None, Some(n)) => format!("up to {n} MiB of guest memory"),
        (None, None) => return String::new(),
    };
    format!(". It holds {amount}")
}

fn idle(status: &Value, binary: &str, home: &str) -> Observation {
    let runs = bytes(&status["graph_runs"]);
    let resident = running(status)
        .then(|| bytes(&status["provider_memory"]["physical_footprint_bytes"]))
        .flatten();
    let guest = bytes(&status["guest_memory_mib"]);
    let stop = || {
        format!(
            "{} --candidate-root {} runtime down --json",
            quote(binary),
            quote(home)
        )
    };
    let (state, level, detail) = if matches!(
        status["phase"].as_str(),
        Some("stopped" | "uninitialized" | "process-exited")
    ) || status["process_alive"] == false
    {
        (
            "stopped",
            "ok",
            "The native VM pool is not running.".to_owned(),
        )
    } else if running(status) && status["pool_idle"] == true {
        (
            "idle",
            "warn",
            format!(
                "The native VM pool is running and nothing uses it: no project graph, running or retained, and no exec session{}. Stop it with: {}",
                memory(resident, guest),
                stop()
            ),
        )
    } else if running(status) && status["pool_idle"] == false {
        let msg = if status["live_runs"].as_array().is_some_and(Vec::is_empty) {
            format!(
                "No project graph is running. When you are finished using the pool, stop it with: {}",
                stop()
            )
        } else if let Some(n) = runs.filter(|n| *n > 0) {
            format!(
                "The native VM pool records {n} project graph{}, running or retained.",
                if n == 1 { "" } else { "s" }
            )
        } else {
            "The native VM pool is in use.".into()
        };
        ("in_use", "ok", msg)
    } else {
        let msg = if status.is_null() {
            "Native runtime status unavailable; pool idleness could not be checked."
        } else {
            "The runtime could not establish the native VM pool's state or users; pool idleness could not be checked."
        };
        ("unknown", "warn", msg.to_owned())
    };
    Observation {
        level,
        detail,
        field: "nativePool",
        report: json!({"state":state,"graphRuns":runs,"memoryBytes":resident,"guestMemoryMib":guest}),
    }
}

fn capacity(running: bool, probe: &Value) -> Observation {
    let admitted = (!running).then(|| probe["admitted"].as_bool()).flatten();
    let data = if admitted.is_some() {
        probe
    } else {
        &Value::Null
    };
    let free = bytes(&data["disk_free_bytes"]);
    let disk = bytes(&data["minimum_disk_free_bytes"]);
    let available = bytes(&data["free_plus_file_cache_estimate_bytes"]);
    let memory = bytes(&data["minimum_free_memory_bytes"]);
    let first = match data["disk_budget_basis"].as_str() {
        Some(admission::NEW) => Some(true),
        Some(admission::LIVE | admission::STOPPED) => Some(false),
        _ => None,
    };
    let mut reasons = Vec::new();
    let (state, level, detail) = match admitted {
        None if running => (
            "running",
            "ok",
            "The shared pool is running. Projects that join it skip the pool startup check."
                .to_owned(),
        ),
        None => (
            "unknown",
            "warn",
            "Hack could not check shared pool capacity. The runtime probe gave no answer."
                .to_owned(),
        ),
        Some(true) => {
            let mut sentences = vec!["This Mac has room to start the shared pool.".to_owned()];
            if let (Some(n), Some(limit)) = (free, disk) {
                let which = match first {
                    Some(true) => "a first start",
                    Some(false) => "a start with the VM in place",
                    None => "a start",
                };
                sentences.push(format!(
                    "Free disk is {} ({which} needs {}).",
                    observed(n),
                    required(limit)
                ));
            }
            if let (Some(n), Some(limit)) = (available, memory) {
                sentences.push(format!(
                    "Available memory is {} (a start needs {}).",
                    observed(n),
                    required(limit)
                ));
            }
            ("admitted", "ok", sentences.join(" "))
        }
        Some(false) => {
            let detail = if let Some(failure) = admission::checked(&data["refusal"]) {
                reasons = admission::public_reasons(&failure);
                format!(
                    "The shared pool cannot start now. This check does not cover Direct VMs. {}, then run hack up.",
                    admission::explanation(&failure)
                )
            } else {
                "The shared pool cannot start now. The runtime gave no reason this version can read.".to_owned()
            };
            ("refused", "warn", detail)
        }
    };
    Observation {
        level,
        detail,
        field: "nativeStartCapacity",
        report: json!({"state":state,"diskFreeBytes":free,"diskRequiredBytes":disk,"firstStart":first,"memoryAvailableBytes":available,"memoryRequiredBytes":memory,"reasons":reasons}),
    }
}

const STATUS: &[&str] = &["runtime", "status", "--json"];
const PROBE: &[&str] = &["runtime", "probe", "--profile", "development", "--json"];

fn inspect(
    audit: &mut Audit,
    binary: &str,
    home: &str,
    mut ask: impl FnMut(&[&str]) -> Option<Value>,
) -> Value {
    let start = Instant::now();
    let status = ask(STATUS).unwrap_or_default();
    idle(&status, binary, home).record(audit, "native pool idle", start);
    // A change between the two checks is allowed. Only the second
    // observation decides whether the development probe is relevant.
    let start = Instant::now();
    let live = running(&ask(STATUS).unwrap_or_default());
    let probe = if live {
        Value::Null
    } else {
        ask(PROBE).unwrap_or_default()
    };
    capacity(live, &probe).record(audit, "native start capacity", start);
    status
}

pub(super) fn observe(audit: &mut Audit, runtime: &Runtime<'_>, cwd: &Path) -> Value {
    inspect(
        audit,
        &runtime.binary.to_string_lossy(),
        &runtime.home.to_string_lossy(),
        |args| runtime.read(args, Some(cwd), Duration::from_secs(10)),
    )
}

#[cfg(test)]
mod tests;
