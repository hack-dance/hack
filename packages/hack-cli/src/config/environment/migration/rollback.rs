//! Restore preimages from the private upgrade snapshot. A snapshot is
//! selected through this project's existing journal, never by path alone.
use super::{
    journal::{FileState, Journal, Kind},
    snapshot::Snapshot,
    storage::{self, Lock, component},
    *,
};
use crate::process::uuid;
use std::{
    ffi::CString,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Restoration {
    path: PathBuf,
    label: String,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    kept_as: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Preserved {
    path: PathBuf,
    backup_path: PathBuf,
}

#[derive(Serialize)]
struct Restored {
    status: &'static str,
    results: Vec<Restoration>,
    preserved: Vec<Preserved>,
    warnings: [&'static str; 1],
    #[serde(skip_serializing_if = "Option::is_none")]
    retained: Option<Vec<PathBuf>>,
}

struct Target {
    before: FileState,
    current: FileState,
}

const WARNING: &str = "Rollback restores original file permissions too. After recovery, run hack doctor --fix --path <project> to review them.";
const CHANGED: &str = "The file changed since the upgrade step wrote it; left unchanged. Check it, then rerun with overwrite to keep the current file in the snapshot and restore the snapshot's copy.";
const FAILED: &str = "The file could not be restored at this path; left as it was.";

pub(super) fn matches(current: &FileState, expected: &FileState) -> bool {
    current.path == expected.path
        && current.sha256 == expected.sha256
        && current.size == expected.size
        && (current.mode == expected.mode || current.mode == expected.mode.map(|m| m & 0o600))
}

fn original_order(j: &Journal) -> (Vec<FileState>, Vec<PathBuf>) {
    let mut retained: Vec<_> = j
        .writes
        .iter()
        .filter(|w| matches!(w.kind, Kind::StagingGuard | Kind::Key))
        .map(|w| w.after.path.clone())
        .collect();
    let root = &j.project.project_root;
    if retained.contains(&root.join(".hack.secret.key")) {
        retained.push(root.join(".gitignore"));
    }
    let files = j
        .sources
        .iter()
        .filter(|file| !j.writes.iter().any(|w| w.before.path == file.path))
        .chain(j.writes.iter().rev().map(|w| {
            j.sources
                .iter()
                .find(|s| s.path == w.before.path)
                .unwrap_or(&w.before)
        }))
        .filter(|file| !retained.contains(&file.path))
        .cloned()
        .collect();
    (files, retained)
}

fn targets(
    lock: &Lock,
    j: &Journal,
    files: Vec<FileState>,
    preserve: bool,
) -> Outcome<Vec<Target>> {
    let mut pending = vec![];
    for before in files {
        j.current(lock)?;
        let current = FileState::read(&before.path)?;
        let publication = j.writes.iter().find(|w| w.after.path == before.path);
        let expected = match (publication, j.edit(&before.path)) {
            (Some(w), _) if w.kind == Kind::Compose => &w.after,
            (_, Some(edit)) if edit.committed || current != edit.before => &edit.after,
            (Some(w), _) => &w.after,
            _ => &before,
        };
        // Provider files are observed inputs, never rollback destinations.
        if current != before
            && j.store
                .as_ref()
                .is_some_and(|s| before.path == s.path || before.path == s.key_path)
        {
            return Err(refuse());
        }
        let unchanged = if j.removed.contains(&before.path) {
            current.sha256.is_none()
        } else {
            matches(&current, expected)
        };
        if !preserve && current != before && !unchanged {
            let path = serde_json::to_string(&before.path).map_err(|_| refuse())?;
            let manifest = serde_json::to_string(&j.manifest_path).map_err(|_| refuse())?;
            return Err(Failure::Message(format!(
                "Env rollback refused a changed file: {path}. Review it, or restore originals while keeping later bytes privately with hack env migrate --rollback-manifest {manifest} --preserve-changes (values omitted)."
            )));
        }
        pending.push(Target { before, current })
    }
    Ok(pending)
}

fn plain_file(path: &Path) -> Outcome<fs::Metadata> {
    let m = path.symlink_metadata().map_err(|_| refuse())?;
    // SAFETY: getuid takes no arguments.
    if !m.is_file() || m.nlink() != 1 || m.uid() != unsafe { libc::getuid() } {
        return Err(refuse());
    }
    Ok(m)
}

fn displaced_name(path: &Path) -> Outcome<(String, String)> {
    let key = &digest(path.to_str().ok_or_else(refuse)?.as_bytes())[..16];
    let suffix = component(path)?.into_string().map_err(|_| refuse())?;
    Ok((format!("{key}-"), format!("-{suffix}")))
}

/// A keyed file denotes an interrupted move. Keep the same convention as
/// the snapshot reader and only clear the key after the path is settled.
pub(super) fn displace(
    parent: &Directory,
    displaced: &Directory,
    current: &FileState,
) -> Outcome<PathBuf> {
    let path = &current.path;
    let name = component(path)?;
    let (prefix, suffix) = displaced_name(path)?;
    let stamp = output::now().replace(['-', ':'], "");
    let random = uuid().map_err(|_| refuse())?;
    let kept = displaced
        .path()
        .join(format!("{prefix}{stamp}-{}{suffix}", &random[..8]));
    let aside = component(&kept)?;
    let before = plain_file(path)?;
    if path.parent() != Some(parent.path())
        || &FileState::read(path)? != current
        || !parent.names(&name, &before)
    {
        return Err(refuse());
    }
    parent
        .move_exclusive(&name, displaced, &aside)
        .map_err(|_| refuse())?;
    let mut expected = current.clone();
    expected.path = kept.clone();
    if !displaced.names(&aside, &before) || FileState::read(&kept).ok().as_ref() != Some(&expected)
    {
        // Preserve an edit made between the final read and rename. If the
        // old path has been reoccupied, never replace the new occupant.
        let _ = displaced.move_exclusive(&aside, parent, &name);
        return Err(refuse());
    }
    displaced
        .sync()
        .and_then(|()| parent.sync())
        .map_err(|_| refuse())?;
    Ok(kept)
}

pub(super) fn settle(displaced: &Directory, path: &Path) -> Outcome<Option<PathBuf>> {
    let (prefix, suffix) = displaced_name(path)?;
    let mut candidates = vec![];
    for item in fs::read_dir(displaced.path()).map_err(|_| refuse())? {
        let name = item
            .map_err(|_| refuse())?
            .file_name()
            .into_string()
            .map_err(|_| refuse())?;
        if name.starts_with(&prefix) && name.ends_with(&suffix) {
            candidates.push(name)
        }
    }
    candidates.sort();
    let mut latest = None;
    for name in candidates {
        let source = displaced.path().join(&name);
        let bare = &name[prefix.len()..];
        if bare.is_empty() || bare == "." || bare == ".." {
            return Err(refuse());
        }
        let target = displaced.path().join(bare);
        let info = plain_file(&source)?;
        let renamed = component(&target)?;
        displaced
            .move_exclusive(&component(&source)?, displaced, &renamed)
            .map_err(|_| refuse())?;
        if !displaced.names(&renamed, &info) {
            return Err(refuse());
        }
        latest = Some(target);
    }
    displaced.sync().map_err(|_| refuse())?;
    Ok(latest)
}

struct Staged<'a> {
    dir: &'a Directory,
    name: CString,
    file: fs::File,
}
impl Drop for Staged<'_> {
    fn drop(&mut self) {
        if self
            .file
            .metadata()
            .is_ok_and(|m| self.dir.names(&self.name, &m))
        {
            self.dir.unlink(&self.name)
        }
    }
}
impl<'a> Staged<'a> {
    fn new(dir: &'a Directory, snapshot: &Snapshot, before: &FileState) -> Outcome<Option<Self>> {
        let Some(data) = snapshot.original(before)? else {
            return Ok(None);
        };
        let name = CString::new(format!("restore-{}", uuid().map_err(|_| refuse())?))
            .map_err(|_| refuse())?;
        let file = dir
            .file(&name, libc::O_CREAT | libc::O_WRONLY | libc::O_EXCL)
            .map_err(|_| refuse())?;
        let mut stage = Self { dir, name, file };
        let mode = before.mode.ok_or_else(refuse)?;
        stage
            .file
            .write_all(&data)
            .and_then(|()| stage.file.set_permissions(fs::Permissions::from_mode(mode)))
            .and_then(|()| stage.file.sync_all())
            .map_err(|_| refuse())?;
        Ok(Some(stage))
    }
    fn publish(&self, dir: &Directory, name: &std::ffi::CStr) -> Outcome<()> {
        let m = self.file.metadata().map_err(|_| refuse())?;
        if !self.dir.names(&self.name, &m) {
            return Err(refuse());
        }
        self.dir
            .move_exclusive(&self.name, dir, name)
            .map_err(|_| refuse())?;
        if !dir.names(name, &m) {
            return Err(refuse());
        }
        dir.sync().map_err(|_| refuse())
    }
}

fn restore(lock: &Lock, j: &Journal, snapshot: &Snapshot, target: &Target) -> Outcome<Restoration> {
    let path = &target.before.path;
    let mut result = Restoration {
        path: path.clone(),
        label: format!("env migration: {}", path.display()),
        status: "already-restored",
        kept_as: None,
        message: None,
    };
    j.current(lock)?;
    if FileState::read(path)? != target.current {
        return Err(refuse());
    }
    let displaced = snapshot.private("displaced")?;
    if target.current == target.before {
        result.kept_as = settle(&displaced, path)?;
        return Ok(result);
    }
    let parent = Directory::hold(path.parent().ok_or_else(refuse)?, false).ok_or_else(refuse)?;
    let name = component(path)?;
    let staging = snapshot.private("staging")?;
    let stage = Staged::new(&staging, snapshot, &target.before)?;
    j.current(lock)?;
    if target.current.sha256.is_some() {
        result.kept_as = Some(displace(&parent, &displaced, &target.current)?);
    }
    if let Some(stage) = stage {
        if stage.publish(&parent, &name).is_err() {
            if let Some(backup) = &result.kept_as
                && displaced
                    .move_exclusive(&component(backup)?, &parent, &name)
                    .is_ok()
            {
                result.kept_as = None;
            }
            result.status = "conflict";
            result.message = Some(CHANGED);
            return Ok(result);
        }
        result.status = "restored"
    } else {
        result.status = "moved-aside"
    }
    if FileState::read(path)? != target.before {
        result.status = "conflict";
        result.message = Some(CHANGED);
        return Ok(result);
    }
    result.kept_as = settle(&displaced, path)?;
    Ok(result)
}

fn prepare(lock: &Lock, j: &mut Journal) -> Outcome<Vec<FileState>> {
    let (files, _) = original_order(j);
    let mut removed = j.removed.clone();
    if j.state == State::Cleaning {
        for file in &j.removable {
            if !removed.contains(file) && FileState::read(file)?.sha256.is_none() {
                removed.push(file.clone())
            }
        }
    }
    j.save(lock, |next| {
        next.state = State::RollingBack;
        next.removed = removed;
    })?;
    Ok(files)
}

pub(super) fn rollback(
    ctx: &Context,
    cmd: &Invocation,
    path: &str,
    prior: &Journal,
) -> Outcome<io::Result<ExitCode>> {
    if settings::absolute(Path::new(path)).as_ref() != Some(&prior.manifest_path) {
        return Err(refuse());
    }
    if std::env::var_os("GIT_DIR").is_some() || std::env::var_os("GIT_WORK_TREE").is_some() {
        return Err(Failure::Transfer);
    }
    prior.scope(ctx)?;
    storage::locked(ctx, |lock| {
        prior.current(lock)?;
        let mut j = prior.clone();
        let mut snapshot = Snapshot::load(lock, &j)?;
        let files = prepare(lock, &mut j)?;
        let targets = targets(lock, &j, files, cmd.flag("preserve-changes"))?;
        for target in &targets {
            if target.current != target.before {
                j.current(lock)?;
                snapshot.record(&target.current)?
            }
        }
        let mut results = vec![];
        let mut preserved = vec![];
        let mut complete = true;
        for target in &targets {
            j.current(lock)?;
            let result = restore(lock, &j, &snapshot, target).unwrap_or_else(|_| Restoration {
                path: target.before.path.clone(),
                label: format!("env migration: {}", target.before.path.display()),
                status: "error",
                kept_as: None,
                message: Some(FAILED),
            });
            if let Some(file) = &result.kept_as {
                preserved.push(Preserved {
                    path: result.path.clone(),
                    backup_path: file.clone(),
                })
            }
            complete = result.message.is_none();
            results.push(result);
            if !complete {
                break;
            }
        }
        if complete {
            for target in &targets {
                if FileState::read(&target.before.path)? != target.before {
                    return Err(refuse());
                }
            }
            j.save(lock, |j| j.state = State::RolledBack)?;
            payloads::purge(lock);
        }
        let data = Restored {
            status: if complete { "restored" } else { "incomplete" },
            results,
            preserved,
            warnings: [WARNING],
            retained: complete.then(|| original_order(&j).1),
        };
        Ok(
            emit(cmd.flag("json"), data)
                .map(|exit| if complete { exit } else { ExitCode::FAILURE }),
        )
    })
}
