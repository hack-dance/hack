//! Join host services to the Compose instance that actually owns the checkout.
use super::{Container, Value, json};
use crate::compose::{lifecycle_records, mux, supervisor};
use std::{path::Path, sync::atomic::AtomicUsize};

fn lines(argv: &[&str], signal: &AtomicUsize) -> Vec<String> {
    let Some(out) = mux::query(argv, signal) else {
        return vec![];
    };
    if !out.status.success() {
        return vec![];
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|s| s.trim().to_owned())
        .collect()
}

fn token(name: &str) -> String {
    let mut result = String::new();
    let mut separator = false;
    for c in name.trim().to_ascii_lowercase().chars() {
        if c.is_ascii_alphanumeric() || "_.-".contains(c) {
            result.push(c);
            separator = false;
        } else if !separator {
            result.push('-');
            separator = true;
        }
    }
    if result.is_empty() {
        "process".into()
    } else {
        result
    }
}

fn entry(dir: &Path, project: &str) -> Option<Option<Value>> {
    Some(
        lifecycle_records(dir)?
            .into_iter()
            .find(|row| row["composeProject"] == project),
    )
}

fn process_row(dir: &Path, id: String, name: String, state: &str, labels: Value) -> Container {
    let status = if labels["hack.lifecycle.error"] == "state_unreadable" {
        "Unknown (lifecycle: state_unreadable)"
    } else {
        match state {
            "running" => "Up (lifecycle)",
            "exited" => "Exited (lifecycle)",
            _ => "Unknown (lifecycle)",
        }
    };
    Container {
        id,
        dir: Some(dir.to_owned()),
        labels,
        base: json!({"Names":name,"State":state,"Status":status,"Ports":""}),
        detail: json!({"State":{"Status":state}}),
    }
}

pub(crate) fn processes(
    project: &str,
    dir: &Path,
    signal: &AtomicUsize,
) -> Vec<(String, Container)> {
    let mut rows = vec![];
    let record = match entry(dir, project) {
        Some(None) => return rows,
        Some(Some(row)) => row,
        None => {
            return vec![(
                "lifecycle-state".into(),
                process_row(
                    dir,
                    format!("lifecycle-state-{project}"),
                    format!("{project}-lifecycle-state"),
                    "unknown",
                    json!({"hack.lifecycle.process":"true","hack.lifecycle.error":"state_unreadable"}),
                ),
            )];
        }
    };
    let session = record["sessionName"].as_str().unwrap_or_default();
    let backend = record["backend"].as_str().unwrap_or_default();
    let observed = if backend == "supervisor" {
        supervisor::observe(dir, &record, signal)
    } else {
        None
    };
    let windows = match backend {
        "tmux" => lines(
            &[
                "tmux",
                "list-windows",
                "-t",
                session,
                "-F",
                "#{window_name}",
            ],
            signal,
        ),
        "zellij" => lines(&["zellij", "list-sessions", "--no-formatting"], signal),
        _ => vec![],
    };
    for process in record["processes"].as_array().into_iter().flatten() {
        let Some(service) = process["name"].as_str() else {
            continue;
        };
        let Some(window) = process["windowName"].as_str() else {
            continue;
        };
        let state = match backend {
            "tmux" if windows.iter().any(|n| n == window) => "running",
            "zellij"
                if windows.iter().any(|n| {
                    !n.contains("(EXITED")
                        && n.split(" [").next().and_then(|s| s.split(" (").next()) == Some(session)
                }) =>
            {
                "running"
            }
            "tmux" | "zellij" => "exited",
            "supervisor" => match &observed {
                Some(r) if r.live_process_names.iter().any(|item| item == service) => "running",
                Some(r) if !r.unknown_process_names.iter().any(|item| item == service) => "exited",
                _ => "unknown",
            },
            _ => "unknown",
        };
        rows.push((service.to_owned(),process_row(dir,
            format!("lifecycle-{project}-{}", token(service)),
            format!("{project}-lifecycle-{window}"),
            state, json!({"hack.lifecycle.process":"true","hack.lifecycle.session":session,"hack.lifecycle.backend":backend,"hack.lifecycle.window":window,"hack.lifecycle.log_path":process["logPath"]})
        )));
    }
    rows
}
