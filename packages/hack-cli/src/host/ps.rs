//! Report host command receipts using one process census. Existing lifecycle
//! sessions also need their actual supervisor or mux to establish ownership.
use super::{
    processes::Snapshot,
    record::{Lifetime, Observed, Status, timestamp},
    store::Store,
};
use crate::{
    cli::Invocation,
    output,
    process::{QuitSignals, interrupted_exit},
    project, settings,
};
use serde::Serialize;
use std::{io, process::ExitCode};

mod lifecycle;

pub(super) fn show(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["project", "json", "no-interactive"]) {
        return None;
    }
    let filter = cmd.value("project");
    if let Some(name) = filter {
        project::selector(name).ok()?;
    }
    let selected = settings::activated_cli_home().ok()?;
    let path = match &selected {
        Some(home) => home.join("projects.json"),
        None => settings::config_path()?.with_file_name("projects.json"),
    };
    if !path.is_absolute() {
        return None;
    }
    let home = selected.or_else(settings::home)?;
    let color = settings::color()?;
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let plan = lifecycle::plan(&path, filter)?;
    let store = Store::open(&home)?;
    let mut records = match &store {
        Some(store) => store.records()?,
        None => vec![],
    };
    let snapshot = Snapshot::read(None, signal);
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    if plan != lifecycle::plan(&path, filter)? {
        return None;
    }
    // Bound the live-tree projection before modifying a receipt. Past this
    // point no path can transfer the operation to another handler.
    if snapshot
        .as_ref()
        .is_some_and(|s| s.len().saturating_mul(records.len()) > 4_000_000)
    {
        return None;
    }
    let stamp = output::now();
    let now = timestamp(&stamp)?;
    let lifecycle = lifecycle::observe(&plan, snapshot.as_ref(), signal);
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    if let (Some(store), Some(snapshot)) = (&store, &snapshot) {
        store.reconcile(&mut records, snapshot, &stamp);
    }
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    let commands: Vec<_> = records
        .into_iter()
        .filter(|r| filter.is_none_or(|s| s == r.project))
        .map(|record| record.observe(snapshot.as_ref(), now))
        .collect();
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Report {
        generated_at: String,
        snapshot_available: bool,
        commands: Vec<Observed>,
        lifecycle: Vec<serde_json::Value>,
    }
    Some(if cmd.flag("json") {
        output::stream::json(
            Report {
                generated_at: output::now(),
                snapshot_available: snapshot.is_some(),
                commands,
                lifecycle,
            },
            signal,
        )
    } else {
        output::stream::write(signal, |out| {
            table(out, &commands, color)?;
            lifecycle::table(out, &lifecycle, color)
        })
    })
}

fn cpu(ms: f64) -> String {
    // At an exact binary half-centisecond JavaScript rounds upward.
    let sec = ms / 1000.;
    let sec = if matches!(sec.fract(), 0.125 | 0.625) {
        sec.next_up()
    } else {
        sec
    };
    format!("{sec:.2}")
}

fn table(out: &mut dyn io::Write, commands: &[Observed], color: bool) -> io::Result<()> {
    let rows: Vec<_> = commands
        .iter()
        .map(|row| {
            let r = &row.record;
            let lifetime = match r.lifetime {
                Lifetime::Command => "command",
                Lifetime::Bounded => "bounded",
                Lifetime::Persistent => "persistent",
            };
            let status = match r.status {
                Status::Running => "running",
                Status::Exited => "exited",
                Status::Cancelled => "cancelled",
                Status::TimedOut => "timed_out",
                Status::Interrupted => "interrupted",
                Status::Orphaned => "orphaned",
                Status::Unknown => "unknown",
            };
            [
                r.project.clone(),
                r.executable.clone(),
                r.child.pid.to_string(),
                lifetime.to_owned(),
                status.to_owned(),
                output::duration(row.elapsed_ms as f64 / 1000.)
                    .trim_end_matches('s')
                    .to_owned(),
                row.live_cpu_time_ms
                    .as_ref()
                    .or(r.cpu_time_ms.as_ref())
                    .and_then(|n| n.as_f64())
                    .map(cpu)
                    .unwrap_or_else(|| "n/a".into()),
                r.process_group_id
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "shared".into()),
            ]
        })
        .collect();
    let cells = rows
        .iter()
        .map(|r| r.each_ref().map(String::as_str))
        .collect::<Vec<_>>();
    output::display::write_table(
        out,
        [
            "Project",
            "Executable",
            "PID",
            "Lifetime",
            "State",
            "Elapsed (s)",
            "CPU (s)",
            "PGID",
        ],
        &cells,
        color,
    )
}
