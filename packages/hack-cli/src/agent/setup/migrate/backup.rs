//! The durable "applying" manifest is already a complete rollback point.
//! Validate the entire manifest before creating the first restore path.
use super::super::create_parents;
use super::{Entry, LINK, Plan, Scope, Status, TARGETS, invalid, plugin, report};
use crate::{
    cli::Invocation,
    inputs::{self, update::Update},
    output,
    process::interrupted_exit,
    saved::Directory,
    settings,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use hack_runtime_core::Hex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    ffi::CString,
    fs,
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

const INVALID: &str = "The migration manifest is missing, unreadable, or not a valid Hack plugin migration backup; nothing was restored.";
const CONFLICT: &str = "A different file now exists at this path; left unchanged. Move it aside and rerun the rollback to restore the backup.";
const CHANGED: &str = "The file changed after it was backed up; left unchanged. Rerun the preview.";
const FAILED: &str = "The file could not be removed; it is recorded in the backup manifest.";
const RESTORE: &str = "The backup could not be restored at this path.";

#[derive(Serialize)]
pub(super) struct ResultRow<'a> {
    pub scope: Scope,
    pub target: &'a str,
    pub path: &'a Path,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<&'static str>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Backup {
    scope: Scope,
    root: PathBuf,
    target: String,
    relative_path: PathBuf,
    path: PathBuf,
    sha256: String,
    mode: u32,
    content_base64: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<String>,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Hex(Sha256::digest(bytes)))
}

impl Backup {
    fn from_entry(entry: &Entry) -> Option<Self> {
        let saved = inputs::Prior::read(&entry.path)?;
        let (mode, _) = saved.perms()?;
        let text = saved.text.as_ref()?;
        if !entry.spec.owned(text)
            || saved.readonly()
            || entry.path.canonicalize().ok()? != entry.path
        {
            return None;
        }
        Some(Self {
            scope: entry.scope,
            root: entry.root.clone(),
            target: entry.target.into(),
            relative_path: entry.spec.path.into(),
            path: entry.path.clone(),
            sha256: digest(text.as_bytes()),
            mode,
            content_base64: STANDARD.encode(text),
            outcome: None,
        })
    }

    fn result(&self, status: &'static str, message: Option<&'static str>) -> ResultRow<'_> {
        ResultRow {
            scope: self.scope,
            target: &self.target,
            path: &self.path,
            status,
            message,
            reason: (message == Some(LINK)).then_some("symlinked-path"),
        }
    }

    fn validate(&self) -> Option<Vec<u8>> {
        let spec = TARGETS
            .iter()
            .find(|t| t.id == self.target && t.applies(self.scope, &plugin::CLIENTS))?;
        if !self.root.is_absolute()
            || settings::absolute(&self.root)? != self.root
            || self.relative_path != Path::new(spec.path)
            || self.root.join(spec.path) != self.path
            || !matches!(self.mode, 0o400 | 0o440 | 0o444 | 0o600 | 0o640 | 0o644)
        {
            return None;
        }
        let bytes = STANDARD.decode(&self.content_base64).ok()?;
        if self.sha256 != digest(&bytes) || !spec.owned(std::str::from_utf8(&bytes).ok()?) {
            return None;
        }
        Some(bytes)
    }

    fn remove(&self, signal: &AtomicUsize, authorized: impl FnOnce() -> bool) -> ResultRow<'_> {
        if inputs::absent(&self.path) {
            return self.result("missing", None);
        }
        if self.path.canonicalize().is_ok_and(|path| path != self.path) {
            return self.result("preserved", Some(LINK));
        }
        let Some(parent) = self.path.parent().and_then(|p| Directory::hold(p, false)) else {
            return self.result("error", Some(FAILED));
        };
        let Some(update) = Update::read(&self.path) else {
            return self.result("error", Some(FAILED));
        };
        if !update
            .previous()
            .is_some_and(|text| digest(text.as_bytes()) == self.sha256)
            || !self
                .path
                .symlink_metadata()
                .is_ok_and(|m| m.permissions().mode() & 0o7777 == self.mode)
        {
            return self.result("changed", Some(CHANGED));
        }
        if !authorized() || update.remove(signal).is_err() {
            return self.result("error", Some(FAILED));
        }
        // Remove an empty skill leaf only. Never remove support files.
        if parent.check().is_some() {
            let _ = fs::remove_dir(parent.path());
        }
        self.result("removed", None)
    }

    fn restore(&self, bytes: &[u8], signal: &AtomicUsize) -> ResultRow<'_> {
        if !inputs::absent(&self.path) {
            return if self.path.canonicalize().is_ok_and(|path| path == self.path)
                && settings::read_regular(&self.path, bytes.len())
                    .as_deref()
                    .is_ok_and(|data| data == bytes)
            {
                self.result("already-present", None)
            } else {
                self.result("conflict", Some(CONFLICT))
            };
        }
        match write_new(&self.path, bytes, self.mode, signal) {
            Ok(()) => self.result("restored", None),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                self.result("conflict", Some(CONFLICT))
            }
            Err(_) => self.result("error", Some(RESTORE)),
        }
    }
}

fn active(signal: &AtomicUsize) -> io::Result<()> {
    if interrupted_exit(signal).is_some() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

fn write_new(path: &Path, bytes: &[u8], mode: u32, signal: &AtomicUsize) -> io::Result<()> {
    active(signal)?;
    let parent = path.parent().ok_or_else(invalid)?;
    create_parents(parent, signal)?;
    let directory = Directory::hold(parent, false).ok_or_else(invalid)?;
    let target = CString::new(path.file_name().ok_or_else(invalid)?.as_encoded_bytes())?;
    let temp = CString::new(format!(
        ".restore-{:016x}",
        getrandom::u64().map_err(|_| invalid())?
    ))?;
    let mut file = directory.file(&temp, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        active(signal)?;
        directory.publish_exclusive(&temp, &target, &file)
    })();
    if file.metadata().is_ok_and(|m| directory.names(&temp, &m)) {
        directory.unlink(&temp);
    }
    result?;
    directory.sync()
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    version: u32,
    kind: String,
    id: String,
    created_at: String,
    state: String,
    entries: Vec<Backup>,
}

impl Manifest {
    fn encode(&self) -> io::Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec_pretty(self)?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    fn read(path: &Path) -> Option<(Self, Vec<Vec<u8>>)> {
        let manifest: Self =
            serde_json::from_slice(&settings::read_regular(path, 16 * 1024 * 1024).ok()?).ok()?;
        if manifest.version != 1
            || manifest.kind != "hack-plugin-migration"
            || !matches!(manifest.state.as_str(), "applied" | "applying")
        {
            return None;
        }
        let mut seen = HashMap::new();
        let mut bytes = Vec::new();
        for item in &manifest.entries {
            if seen
                .insert(&item.path, (&item.sha256, item.mode))
                .is_some_and(|prev| prev != (&item.sha256, item.mode))
            {
                return None;
            }
            bytes.push(item.validate()?);
        }
        Some((manifest, bytes))
    }
}

fn verified(plan: &Plan, entry: &Entry, home: &Path) -> bool {
    plan.checks.iter().any(|check| {
        check.scope == entry.scope
            && (check.client == entry.replacement
                || entry.replacement == "shared" && check.client != "cursor")
            && (check.status == "skipped"
                || check.status == "verified"
                    && plugin::check(check.client, check.scope, &entry.root, home) == "verified")
    })
}

pub(super) fn apply(
    cmd: &Invocation,
    plan: &Plan,
    home: Option<&Path>,
    signal: &AtomicUsize,
) -> Status {
    let refuse = |reason| report::apply(cmd, plan, Some(reason), None, &[]);
    if plan.entries.iter().any(|e| e.action == "error") {
        return refuse("scope-error");
    }
    if plan.entries.iter().any(|e| e.action == "blocked") {
        return refuse("blocked");
    }
    let targets = plan
        .entries
        .iter()
        .filter(|e| e.action == "remove")
        .collect::<Vec<_>>();
    if targets.is_empty() {
        return report::apply(cmd, plan, None, None, &[]);
    }
    let Some(entries) = targets
        .iter()
        .map(|e| Backup::from_entry(e))
        .collect::<Option<Vec<_>>>()
    else {
        return refuse("backup-failed");
    };
    let home = home.ok_or_else(invalid)?;
    let root = settings::home()
        .ok_or_else(invalid)?
        .join("agent-migrations");
    let now = output::now();
    let stamp = now[..19].replace(['-', ':'], "");
    let id = format!(
        "plugin-migration-{stamp}Z-{:08x}",
        getrandom::u32().map_err(|_| invalid())?
    );
    let filename = format!("{id}.json");
    let path = root.join(&filename);
    let name = CString::new(filename)?;
    let mut manifest = Manifest {
        version: 1,
        kind: "hack-plugin-migration".into(),
        id,
        created_at: now,
        state: "applying".into(),
        entries,
    };
    let receipt = manifest.encode()?;
    create_parents(&root, signal)?;
    let directory = Directory::hold(&root, true).ok_or_else(invalid)?;
    directory.publish_secret(&name, &receipt, true, || active(signal))?;
    directory.sync()?;
    let current = || {
        directory.check().is_some()
            && settings::read_regular(&path, receipt.len()).is_ok_and(|text| text == receipt)
    };
    let mut results = Vec::new();
    for (copy, entry) in manifest.entries.iter().zip(targets) {
        let outcome = copy.remove(signal, || verified(plan, entry, home) && current());
        results.push((outcome.status, outcome.message));
    }
    for (copy, (status, _)) in manifest.entries.iter_mut().zip(&results) {
        copy.outcome = Some((*status).into())
    }
    manifest.state = "applied".into();
    let saved = directory
        .publish_secret(&name, &manifest.encode()?, false, || {
            active(signal)?;
            current().then_some(()).ok_or_else(invalid)
        })
        .and_then(|()| directory.sync());
    let results = manifest
        .entries
        .iter()
        .zip(results)
        .map(|(item, (status, msg))| item.result(status, msg))
        .collect::<Vec<_>>();
    let rendered = report::apply(cmd, plan, None, Some(&path), &results)?;
    if saved.is_err() {
        output::diagnostic(
            "The migration receipt changed or could not be finalized. Check the original applying manifest before recovery.",
        );
        return Ok(std::process::ExitCode::FAILURE);
    }
    Ok(rendered)
}

pub(super) fn rollback(cmd: &Invocation, path: &Path, signal: &AtomicUsize) -> Status {
    let Some((manifest, bytes)) = Manifest::read(path) else {
        return report::rollback(cmd, Some(INVALID), &[]);
    };
    let results = manifest
        .entries
        .iter()
        .zip(bytes)
        .map(|(item, bytes)| item.restore(&bytes, signal))
        .collect::<Vec<_>>();
    report::rollback(cmd, None, &results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;

    #[test]
    fn revalidate_the_backup_and_target_at_removal() {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("setup-{:016x}", getrandom::u64().unwrap()));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let name = TARGETS[2].path;
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let original = super::super::super::codex::CLI;
        fs::write(&path, original).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let copy = Backup {
            scope: Scope::Project,
            root: root.clone(),
            target: TARGETS[2].id.into(),
            relative_path: name.into(),
            path: path.clone(),
            sha256: digest(original.as_bytes()),
            mode: 0o600,
            content_base64: STANDARD.encode(original),
            outcome: None,
        };
        let signal = AtomicUsize::new(0);
        assert_eq!(copy.remove(&signal, || false).status, "error");
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(
            copy.remove(&signal, || {
                fs::write(&path, "user edit").unwrap();
                true
            })
            .status,
            "error"
        );
        assert_eq!(copy.remove(&signal, || true).status, "changed");
        assert_eq!(fs::read_to_string(&path).unwrap(), "user edit");
        fs::remove_dir_all(root).unwrap();
    }
}
