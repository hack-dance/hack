//! Repair only the selected checkout's machine-local files. Collect candidates
//! before chmod, then compare the open descriptor with the original directory
//! entry. No layer contents or secret provider are needed.
mod warning;
use super::*;
use crate::saved::Directory;
use std::{
    ffi::CString,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
};
pub(super) use warning::warn;

const CHANGED: &str = "file changed during permission update";
fn local(name: &str) -> bool {
    name == ".env"
        || name == ".env.state.json"
        || name.strip_prefix(".env.").is_some_and(|suffix| {
            !suffix.is_empty()
                && !matches!(suffix, "example" | "sample" | "template" | "dist")
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
        || name == "hack.env.local.yaml"
        || name
            .strip_prefix("hack.env.")
            .and_then(|s| s.strip_suffix(".local.yaml"))
            .is_some_and(|s| !s.is_empty())
}
fn generated(name: &str) -> bool {
    name == "compose.override.yml"
        || name
            .strip_prefix("compose.")
            .and_then(|s| s.strip_suffix(".override.yml"))
            .is_some_and(|s| !s.is_empty())
        || name
            .strip_prefix("compose.remote.override.")
            .and_then(|s| s.strip_suffix(".yml"))
            .is_some_and(|s| !s.is_empty())
        || name
            .strip_prefix("foreground-env.")
            .and_then(|s| s.strip_suffix(".override.yml"))
            .is_some_and(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            })
}
use crate::output::label;
struct Candidate {
    path: PathBuf,
    name: CString,
    shown: String,
    parent: Directory,
    before: fs::Metadata,
}

fn unbound(selection: &Selection) -> bool {
    selection
        .project
        .root
        .ancestors()
        .all(|p| inputs::absent(&p.join(".hack/.internal/legacy-compose-adoption-v1")))
}

fn collect(selection: &Selection) -> Option<Vec<Candidate>> {
    let mut files = vec![];
    if !unbound(selection) {
        return None;
    }
    for relative in ["", ".internal", ".branch"] {
        let dir = selection.project.dir.join(relative);
        if inputs::absent(&dir) || !dir.symlink_metadata().ok()?.is_dir() {
            continue;
        }
        let original = Directory::hold(&dir, false)?;
        for item in fs::read_dir(&dir).ok()? {
            let item = item.ok()?;
            let name = item.file_name();
            let name = name.to_str()?;
            if !if relative.is_empty() {
                local(name)
            } else {
                generated(name)
            } {
                continue;
            }
            let path = item.path();
            let before = path.symlink_metadata().ok()?;
            if before.is_file() && before.nlink() != 1 {
                return None;
            }
            let shown = path
                .strip_prefix(&selection.project.root)
                .ok()?
                .to_str()?
                .to_owned();
            files.push(Candidate {
                path,
                name: CString::new(name).ok()?,
                shown,
                parent: Directory::hold(&dir, false)?,
                before,
            });
        }
        original.check()?;
    }
    files.sort_by(|a, b| output::locale_cmp(&a.shown, &b.shown));
    Some(files)
}

#[derive(Serialize)]
struct Item {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_mode: Option<String>,
    mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Serialize, Default)]
struct Report {
    project: String,
    fixed: Vec<Item>,
    already_private: Vec<Item>,
    skipped: Vec<Item>,
    errors: Vec<Item>,
}

impl Candidate {
    fn tighten(&self, selected: &Selection) -> io::Result<bool> {
        let before = &self.before;
        if self.parent.check().is_none() || !self.parent.names(&self.name, before) {
            return Ok(false);
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(&self.path)?;
        let current = file.metadata()?;
        if !current.is_file()
            || current.ino() != before.ino()
            || current.dev() != before.dev()
            || current.nlink() != 1
            || current.uid() != before.uid()
            || current.mode() != before.mode()
            || selected.unchanged().is_none()
            || !unbound(selected)
            || self.parent.check().is_none()
            || !self.parent.names(&self.name, &current)
        {
            return Ok(false);
        }
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        Ok(file.metadata()?.mode() & 0o777 == 0o600 && self.parent.names(&self.name, &current))
    }
    fn apply(self, selected: &Selection, report: &mut Report) {
        let mut item = Item {
            path: label(&self.shown),
            mode: self
                .before
                .is_file()
                .then(|| format!("{:04o}", self.before.mode() & 0o777)),
            previous_mode: None,
            reason: None,
        };
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { libc::getuid() };
        if !self.before.is_file() {
            item.reason = Some("not a regular file".into());
        } else if self.before.uid() != uid {
            item.reason = Some("owned by another user".into());
        } else if self.before.mode() & 0o077 == 0 {
            report.already_private.push(item);
            return;
        } else {
            match self.tighten(selected) {
                Ok(true) => {
                    item.previous_mode = item.mode.replace("0600".into());
                    report.fixed.push(item);
                    return;
                }
                Ok(false) => item.reason = Some(CHANGED.into()),
                Err(e) => {
                    item.reason = Some(e.to_string());
                    report.errors.push(item);
                    return;
                }
            }
        }
        report.skipped.push(item);
    }
}

impl Report {
    fn print(self, json: bool) -> io::Result<ExitCode> {
        let result = if self.errors.is_empty() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
        if json {
            output::json(&self)?;
            return Ok(result);
        }
        for item in &self.fixed {
            output::text(&format!(
                "Fixed {} ({} -> 0600)",
                item.path,
                item.previous_mode.as_deref().unwrap_or_default()
            ))?;
        }
        for item in &self.skipped {
            output::text(&format!(
                "Skipped {}: {}",
                item.path,
                item.reason.as_deref().unwrap_or_default()
            ))?;
        }
        for item in &self.errors {
            output::diagnostic(&format!(
                "Failed {}: {}",
                item.path,
                item.reason.as_deref().unwrap_or_default()
            ));
        }
        if self.fixed.is_empty() && self.skipped.is_empty() && self.errors.is_empty() {
            output::text(if self.already_private.is_empty() {
                "No loose project env files found."
            } else {
                "All project env files are already private (0600)."
            })?;
        }
        Ok(result)
    }
}

fn plan(cmd: &Invocation, signal: &AtomicUsize) -> Option<(Selection, Vec<Candidate>)> {
    let selected = Selection::read(cmd, signal)?;
    let files = collect(&selected)?;
    (Selection::read(cmd, signal)? == selected).then_some((selected, files))
}

// Warnings use a per-project stamp. Do not unlink another writer's lock.
pub fn repair(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["path", "project", "json", "no-interactive"]) {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let prepared = plan(cmd, &signals.status);
    if let Some(code) = crate::process::interrupted_exit(&signals.status) {
        return Some(Ok(code));
    }
    let (selected, files) = prepared?;
    let mut report = Report {
        project: selected.name.clone(),
        ..Default::default()
    };
    for candidate in files {
        if let Some(code) = crate::process::interrupted_exit(&signals.status) {
            return Some(Ok(code));
        }
        candidate.apply(&selected, &mut report);
    }
    if report.errors.is_empty() && (!report.fixed.is_empty() || report.skipped.is_empty()) {
        warning::clear(&selected.home, &selected.project.dir);
    }
    Some(report.print(cmd.flag("json")))
}
