//! Preserve the setup JSON envelope even when a refusal sets exit code 1.
use super::{Invocation, Plan, Scope, Status, TARGETS, backup::ResultRow};
use crate::{launcher::quote, output};
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

fn scope(s: Scope) -> &'static str {
    if s == Scope::Project {
        "Project"
    } else {
        "Global"
    }
}
fn exit(failed: bool) -> ExitCode {
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn detail(out: &mut impl Write, line: &str, width: usize) -> io::Result<()> {
    output::display::indented(out, line, width, "   ")
}

fn describe(title: &str, plan: &Plan) -> io::Result<()> {
    let mut out = io::stdout().lock();
    let width = output::display::columns(&out);
    writeln!(out, "\n{title}")?;
    let size = plan
        .entries
        .iter()
        .map(|e| scope(e.scope).len())
        .max()
        .unwrap_or(0);
    for s in [Scope::Project, Scope::Global] {
        let entries = plan
            .entries
            .iter()
            .filter(|e| e.scope == s)
            .collect::<Vec<_>>();
        if entries.is_empty() {
            continue;
        }
        let count = |action: &str| entries.iter().filter(|e| e.action == action).count();
        let mark = if count("error") > 0 {
            "×"
        } else if count("blocked") + count("preserve") > 0 {
            "!"
        } else {
            "✓"
        };
        writeln!(
            out,
            "{mark}  {:size$}  {} to remove, {} blocked, {} preserved",
            scope(s),
            count("remove"),
            count("blocked"),
            count("preserve")
        )?;
        for check in plan.checks.iter().filter(|check| check.scope == s) {
            if !entries.iter().any(|e| {
                e.action != "absent"
                    && (e.replacement == check.client
                        || e.replacement == "shared" && check.client != "cursor")
            }) {
                continue;
            }
            let client = match check.client {
                "claude" => "Claude Code",
                "codex" => "Codex",
                _ => "Cursor",
            };
            detail(
                &mut out,
                &format!("{client} plugin: {}. {}", check.status, check.message),
                width,
            )?;
        }
        for item in entries {
            let path = item.path.display();
            let label = item.spec.label;
            let msg = item.message.as_deref().unwrap_or_default();
            let text = match item.action {
                "remove" => {
                    format!("{label}: would remove at {path} (replaced by the hack plugin)")
                }
                "blocked" => format!("{label}: blocked at {path}. {msg}"),
                "preserve" => format!("{label}: preserved at {path}. {msg}"),
                "error" => format!("{label}: {msg}"),
                _ => continue,
            };
            detail(&mut out, &text, width)?;
        }
    }
    out.flush()
}

pub(super) fn preview(cmd: &Invocation, plan: &Plan) -> Status {
    let mut counts = serde_json::Map::new();
    for item in &plan.entries {
        let entry = counts.entry(item.action).or_insert(json!(0));
        *entry = json!(entry.as_u64().unwrap_or(0) + 1);
    }
    let failed = counts.contains_key("error");
    if cmd.flag("json") {
        output::result(
            json!({"action":"preview","dryRun":true,"counts":counts,"plugins":plan.checks,"targets":plan.entries}),
        )?;
    } else {
        describe("Plugin migration preview (nothing changed)", plan)?;
        let message = if counts.contains_key("blocked") {
            "install the hack plugin for blocked clients and verify it loads in a fresh session (or pass --skip-plugin-check after checking it yourself). run:"
        } else {
            "back up and remove the marked files. run:"
        };
        let mut command = format!("{message} hack setup migrate --apply");
        for key in ["global", "all-scopes", "claude", "codex", "cursor"] {
            if cmd.flag(key) {
                command.push_str(&format!(" --{key}"))
            }
        }
        for key in ["path", "skip-plugin-check"] {
            if let Some(value) = cmd.value(key) {
                command.push_str(&format!(" --{key} {}", quote(value)))
            }
        }
        output::text(&command)?;
    }
    Ok(exit(failed))
}

fn results(rows: &[ResultRow<'_>], failed: bool, rollback: bool) -> io::Result<()> {
    let mut out = io::stdout().lock();
    let width = output::display::columns(&out);
    let count = |status: &str| rows.iter().filter(|r| r.status == status).count();
    let mark = if failed { "×" } else { "✓" };
    if rollback {
        writeln!(
            out,
            "\nPlugin migration rolled back\n{mark}  Restored  {} restored, {} already present, {} conflicts",
            count("restored"),
            count("already-present"),
            count("conflict")
        )?;
    } else {
        writeln!(
            out,
            "\nPlugin migration applied\n{mark}  Removed  {} removed",
            count("removed")
        )?;
    }
    for row in rows {
        let label = TARGETS
            .iter()
            .find(|t| t.id == row.target)
            .map_or(row.target, |t| t.label);
        let message = row.message.unwrap_or_default();
        detail(
            &mut out,
            &format!(
                "{} {label}: {} at {}. {message}",
                scope(row.scope),
                row.status,
                row.path.display()
            ),
            width,
        )?;
    }
    out.flush()
}

fn error(message: &str) {
    output::diagnostic(&format!("× plugin migration  {message}"))
}

pub(super) fn apply(
    cmd: &Invocation,
    plan: &Plan,
    reason: Option<&str>,
    path: Option<&Path>,
    rows: &[ResultRow<'_>],
) -> Status {
    let failed = reason.is_some() || rows.iter().any(|r| matches!(r.status, "changed" | "error"));
    if cmd.flag("json") {
        let status = if reason.is_some() {
            "refused"
        } else if path.is_some() {
            "applied"
        } else {
            "nothing-to-migrate"
        };
        let mut data = json!({"action":"apply","dryRun":false,"status":status,"manifestPath":path,"plugins":plan.checks,"targets":plan.entries,"results":rows});
        if let Some(reason) = reason {
            data["reason"] = Value::from(reason)
        }
        output::result(data)?;
    } else if let Some(reason) = reason {
        describe("Plugin migration refused", plan)?;
        error(match reason {
            "blocked" => {
                "Migration refused; nothing was changed. The replacement plugin is not verified for at least one client with Hack-owned files."
            }
            "scope-error" => {
                "Migration refused; nothing was changed. A scope root could not be resolved."
            }
            _ => "Migration refused; nothing was changed. A file could not be read for backup.",
        });
    } else if let Some(path) = path {
        results(rows, failed, false)?;
        output::text(&format!(
            "undo with: hack setup migrate --rollback-manifest {}",
            quote(&path.to_string_lossy())
        ))?;
    } else {
        describe("Plugin migration: nothing to remove", plan)?;
    }
    Ok(exit(failed))
}

pub(super) fn rollback(cmd: &Invocation, message: Option<&str>, rows: &[ResultRow<'_>]) -> Status {
    let failed = message.is_some()
        || rows
            .iter()
            .any(|r| matches!(r.status, "error" | "conflict"));
    if cmd.flag("json") {
        let mut data = json!({"action":"rollback","dryRun":false,"status":if message.is_some(){"invalid-manifest"}else{"rolled-back"},"results":rows});
        if let Some(message) = message {
            data["message"] = json!(message)
        }
        output::result(data)?;
    } else if let Some(message) = message {
        error(message)
    } else {
        results(rows, failed, true)?
    }
    Ok(exit(failed))
}
