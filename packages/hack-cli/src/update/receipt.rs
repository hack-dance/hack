//! An installed update remains installed if optional provisioning or
//! daemon reconciliation fails. Surface both outcomes in the receipt.
use super::{
    check::Status,
    install::{self, Installed},
    output, post, visible,
};
use serde::Serialize;
use std::{fmt::Write, io, path::Path, process::ExitCode, sync::atomic::AtomicUsize};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Receipt<'a> {
    #[serde(flatten)]
    status: Status<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repaired: Option<bool>,
    mutagen: install::mutagen::Provision,
    backup_manifest: &'a Path,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    backup_cleanup_warnings: Vec<install::Warning>,
    daemon: post::Outcome,
}

pub(super) fn report(
    mut status: Status<'_>,
    done: Installed,
    signal: &AtomicUsize,
    machine: bool,
) -> io::Result<ExitCode> {
    status.installed = true;
    status.repair_needed = None;
    status.missing_companions.clear();
    let repaired = (!status.update_available).then_some(true);
    let mutagen = install::mutagen::provision(&status.assets_dir, signal);
    let daemon = post::reconcile(status.binary_path, &done, signal);
    if machine {
        output::json(Receipt {
            status,
            repaired,
            mutagen,
            backup_manifest: &done.manifest,
            backup_cleanup_warnings: done.warnings,
            daemon,
        })?;
    } else {
        let action = if repaired.is_some() {
            "Repaired"
        } else {
            "Updated to"
        };
        let mut text = format!(
            "{action} v{}. Backup manifest: {}",
            status.latest,
            visible(&done.manifest)
        );
        for warning in done.warnings {
            write!(
                text,
                "\nWarning: skipped old update backup cleanup ({}): {}",
                visible(&warning.dir),
                warning.reason
            )
            .expect("write to string")
        }
        if let Some(line) = daemon.human() {
            text.push('\n');
            text.push_str(&line)
        }
        output::text(&text)?;
    }
    Ok(ExitCode::SUCCESS)
}
