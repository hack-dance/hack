//! Upgrade operations use the shared snapshot and apply-lock protocol.
//! Once an operation has started it never transfers to a second writer.
mod apply;
mod check;
pub(crate) use check::project::key::doctor_report as env_key_report;
pub(crate) mod manifest;
mod plan;
mod registry;
mod render;
mod report;
mod restore;
mod review;
mod snapshot;
mod targets;

use crate::{
    cli::Invocation,
    launcher, output,
    process::{self, QuitSignals},
    registry_lock::wait,
    settings,
};
use serde_json::{Value, json};
use snapshot::Snapshot;
use std::{
    fmt::Write,
    fs, io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicUsize,
    time::Duration,
};

type Exit = io::Result<ExitCode>;
const INVALID: &str = "The upgrade snapshot manifest is missing, unreadable, not private to this user, or not a valid Hack upgrade snapshot.";
const BUSY: &str =
    "The snapshot is in use; wait for apply or resume to finish before rolling back.";

fn safe(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_control() {
            let _ = write!(out, "\\x{:02x}", c as u32);
        } else {
            out.push(c)
        }
    }
    out
}

struct Cli {
    machine: bool,
    root: PathBuf,
    prefix: String,
}

impl Cli {
    fn new(cmd: &Invocation, exe: &Path) -> Option<Self> {
        let name = launcher::launcher_name(exe)?;
        let compose = name != "hack" && settings::var("HACK_RUNTIME_BACKEND")? == "compose";
        let prefix = if compose {
            format!("HACK_RUNTIME_BACKEND=compose {}", launcher::quote(&name))
        } else {
            launcher::quote(&name)
        };
        Some(Self {
            machine: cmd.flag("json"),
            root: snapshot::root()?,
            prefix,
        })
    }

    fn rollback_command(&self, path: &Path) -> String {
        format!(
            "{} upgrade rollback --rollback-manifest {}",
            self.prefix,
            launcher::quote(&path.to_string_lossy())
        )
    }

    fn refused(&self, detail: Value) -> Exit {
        let message = if detail["reason"] == "root" {
            let reason = detail["rootReason"].as_str().unwrap_or("unwritable");
            format!(
                "The snapshot directory {} cannot be used ({reason}); nothing was written.",
                self.root.display()
            )
        } else {
            let files = detail["targets"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|row| {
                    format!(
                        "{} ({})",
                        row["label"].as_str().unwrap_or_default(),
                        row["reason"].as_str().unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("These files cannot be snapshotted, so nothing was written: {files}.")
        };
        if self.machine {
            output::result(json!({"status":"refused","message":message,"detail":detail}))?
        } else {
            eprintln!("{}", safe(&message))
        }
        Ok(ExitCode::FAILURE)
    }

    fn snapshot(&self, coverage: targets::Coverage) -> Exit {
        let snap = match snapshot::create(&self.root, "hack upgrade snapshot", coverage.targets) {
            Ok(snapshot) => snapshot,
            Err(detail) => return self.refused(detail),
        };
        let rollback = self.rollback_command(&snap.path);
        let entries = &snap.manifest.entries;
        if self.machine {
            let files = entries
                .iter()
                .map(|e| json!({"path":e.path,"label":e.label}))
                .collect::<Vec<_>>();
            output::result(
                json!({"status":"created","id":snap.manifest.id,"manifest_path":snap.path,"files":files,
                "skipped":coverage.skipped,"complete":coverage.gaps.is_empty(),"gaps":coverage.gaps,
                "rollback_command":rollback}),
            )?;
        } else {
            let mut lines = vec![format!(
                "Kept {} file(s) in {}.",
                entries.len(),
                snap.path.parent().unwrap_or(&self.root).display()
            )];
            if !coverage.gaps.is_empty() {
                lines.push(
                    "This snapshot is not a complete recovery point; it does not cover:".into(),
                );
                lines.extend(
                    coverage
                        .gaps
                        .iter()
                        .map(|gap| format!("  {}: {}", gap.name, gap.reason)),
                );
            }
            lines.push("To put them back:".into());
            lines.push(format!("  {rollback}"));
            output::text(&lines.iter().map(|s| safe(s)).collect::<Vec<_>>().join("\n"))?;
        }
        Ok(ExitCode::SUCCESS)
    }

    fn choose(&self) -> Exit {
        let mut found = Vec::new();
        for item in fs::read_dir(&self.root).into_iter().flatten().flatten() {
            if !item.file_name().to_str().is_some_and(manifest::valid_id) {
                continue;
            }
            if let Some(snapshot) = Snapshot::load(&item.path().join("manifest.json")) {
                found.push((snapshot.path, snapshot.manifest));
            }
        }
        found.sort_by(|a, b| output::locale_cmp(&b.1.created_at, &a.1.created_at));
        if self.machine {
            let snapshots = found
                .iter()
                .map(|(path, m)| {
                    json!({"id":m.id,"created_at":m.created_at,
                "purpose":m.purpose,"files":m.entries.len(),"manifest_path":path})
                })
                .collect::<Vec<_>>();
            output::result(json!({"status":"choose","snapshots":snapshots}))?;
        } else if found.is_empty() {
            output::text(&safe(&format!(
                "No upgrade snapshots. Make one with: {} upgrade snapshot",
                self.prefix
            )))?;
        } else {
            let mut lines = vec!["Choose a snapshot to restore (nothing was changed):".to_string()];
            for (path, m) in found {
                lines.push(safe(&format!(
                    "  {}  {} ({} file(s))\n    {}",
                    m.created_at,
                    m.purpose,
                    m.entries.len(),
                    self.rollback_command(&path)
                )));
            }
            output::text(&lines.join("\n"))?;
        }
        Ok(ExitCode::FAILURE)
    }

    fn message(&self, status: &str, message: &str) -> Exit {
        if self.machine {
            output::result(json!({"status":status,"message":message}))?
        } else {
            output::text(&safe(message))?
        }
        Ok(ExitCode::FAILURE)
    }

    fn rollback(&self, path: &Path, overwrite: bool, signal: &AtomicUsize) -> Exit {
        let Some(snapshot) = Snapshot::load(path) else {
            return self.message("invalid-manifest", INVALID);
        };
        let claim =
            match wait::acquire(&snapshot.dir, c"apply.lock", signal, Duration::from_secs(1)) {
                Ok(claim) => claim,
                Err(wait::Error::Timeout { .. }) => return self.message("busy", BUSY),
                Err(_) => return self.message("invalid-manifest", INVALID),
            };
        if snapshot.current().is_none() {
            return self.message("invalid-manifest", INVALID);
        }
        let mut results = Vec::new();
        let mut lines = Vec::new();
        let mut done = true;
        for entry in &snapshot.manifest.entries {
            let valid = || {
                process::interrupted_exit(signal).is_none()
                    && claim.owns().is_some()
                    && snapshot.current().is_some()
            };
            let out = restore::entry(&snapshot, entry, overwrite, valid);
            done &= out.done();
            if self.machine {
                results.push(json!({
                "path":entry.path, "label":entry.label,
                "status":out.status, "kept_as":out.kept, "message":out.message
                }));
            } else {
                let mut line = format!("{:<16} {}", out.status, entry.label);
                if let Some(path) = out.kept {
                    let _ = write!(line, " (previous copy kept at {})", path.display());
                }
                if let Some(message) = out.message {
                    let _ = write!(line, "\n                 {message}");
                }
                lines.push(safe(&line));
            }
        }
        if self.machine {
            output::result(
                json!({"status":if done{"restored"}else{"incomplete"},"results":results}),
            )?;
        } else {
            lines.push(
                if done {
                    "Every file is back as it was in the snapshot."
                } else {
                    "Some files were not restored; see above. Nothing was deleted."
                }
                .to_owned(),
            );
            output::text(&lines.join("\n"))?;
        }
        Ok(process::interrupted_exit(signal).unwrap_or(if done {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }))
    }
}

pub(super) fn run(cmd: &Invocation, exe: &Path) -> Option<Exit> {
    let cli = Cli::new(cmd, exe)?;
    match cmd.path.as_str() {
        "upgrade apply" => apply::command(&cli, cmd, exe),
        "upgrade check" | "upgrade review" => check::command(&cli, cmd, exe),
        "upgrade snapshot" if cmd.only(&["json"]) => {
            let signals = QuitSignals::listen().ok()?;
            let coverage = targets::collect(&signals.status)?;
            if let Some(code) = process::interrupted_exit(&signals.status) {
                return Some(Ok(code));
            }
            Some(cli.snapshot(coverage))
        }
        "upgrade rollback" if cmd.only(&["json", "overwrite", "rollback-manifest"]) => {
            let Some(value) = cmd.value("rollback-manifest") else {
                return Some(cli.choose());
            };
            let value = settings::trim(value);
            if value.is_empty() {
                return output::argument(cmd, exe, "--rollback-manifest needs a manifest path.");
            }
            let path = settings::absolute(Path::new(value))?;
            let signals = QuitSignals::listen().ok()?;
            Some(cli.rollback(&path, cmd.flag("overwrite"), &signals.status))
        }
        _ => None,
    }
}
