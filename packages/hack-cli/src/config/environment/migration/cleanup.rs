//! A successful full start is necessary but insufficient. Compare the exact
//! validated layers, the original snapshot, and delivery under the writer locks.
use super::{
    journal::{FileState, Journal, Kind},
    snapshot::Snapshot,
    storage::{self, Lock, component},
    *,
};
use crate::registry_lock::{Claim, wait};
use std::{ffi::CString, os::unix::fs::MetadataExt};
const FINISH: &str =
    "Finish the env migration before requesting cleanup; no legacy files were removed.";
const INTERRUPTED: &str = "Previous legacy cleanup was interrupted. Restore its snapshot with hack env migrate --rollback-manifest before retrying; remaining files were kept.";
const CHANGED: &str = "Env layers changed since the successful project run. Start the project again before cleanup; no files were removed.";
const DELIVERY: &str = "Refusing legacy env cleanup: source inventory or current delivery changed. No removals were confirmed. No legacy files were removed. Review the refused inputs, run hack up again if env layers changed, then preview cleanup with hack env migrate --cleanup before retrying (values omitted).";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Report<'a> {
    status: &'static str,
    journal_path: &'a Path,
    manifest_path: &'a Path,
    removed: &'a [PathBuf],
}

fn validate(j: &Journal) -> Outcome<()> {
    let layers = j.validated.as_ref().ok_or(Failure::Closed(NEEDS_START))?;
    if receipt::layer_states(j)? != *layers {
        return Err(Failure::Closed(CHANGED));
    }
    Ok(())
}

fn protected(j: &Journal) -> BTreeSet<PathBuf> {
    let mut paths: BTreeSet<_> = j
        .sources
        .iter()
        .filter(|source| {
            source.sha256.is_some() && !j.writes.iter().any(|w| w.before.path == source.path)
        })
        .map(|s| s.path.clone())
        .collect();
    paths.extend(j.removable.iter().cloned());
    let dir = &j.project.project_dir;
    paths.insert(dir.join("hack.env.default.yaml"));
    paths.insert(dir.join("hack.env.local.yaml"));
    for name in &j.overlay_names {
        paths.insert(dir.join(format!("hack.env.{name}.yaml")));
        paths.insert(dir.join(format!("hack.env.{name}.local.yaml")));
    }
    paths
}

fn locks(lock: &Lock, j: &Journal) -> Outcome<Vec<(Directory, CString)>> {
    let mut dirs = vec![];
    for path in protected(j) {
        if j.store
            .as_ref()
            .is_some_and(|s| path == s.path || path == s.key_path)
        {
            continue;
        }
        let parent = path.parent().ok_or_else(refuse)?;
        let root = Directory::hold(parent, false).ok_or_else(refuse)?;
        root.ensure_child(c".internal").map_err(|_| refuse())?;
        let internal = Directory::hold(&parent.join(".internal"), false).ok_or_else(refuse)?;
        let name = component(&path)?.into_string().map_err(|_| refuse())?;
        let key = CString::new(format!("{name}.lock")).map_err(|_| refuse())?;
        dirs.push((internal, key));
    }
    j.current(lock)?;
    Ok(dirs)
}

fn delivery(lock: &Lock, j: &Journal, snapshot: &Snapshot) -> Outcome<()> {
    if j.declared() {
        contract::delivery::check(lock.ctx, j, snapshot).map_err(|_| Failure::Closed(DELIVERY))?;
        return Ok(());
    }
    for path in &j.removable {
        let name = component(path)?.into_string().map_err(|_| refuse())?;
        let (source, text) = FileState::load(path)?;
        if !j
            .sources
            .iter()
            .any(|entry| rollback::matches(&source, entry))
        {
            return Err(refuse());
        }
        let legacy = crate::legacy_env::parse(&text.ok_or_else(refuse)?).ok_or_else(refuse)?;
        let (layers, _) = layers::Layers::load(
            &j.project.project_root,
            None,
            name.strip_prefix(".env."),
            lock.ctx.signal,
        )
        .ok_or_else(refuse)?;
        let values = layers.values("global", false).ok_or_else(refuse)?;
        for (key, value) in &legacy {
            if values.get(key) != Some(value) {
                return Err(Failure::Closed(DELIVERY));
            }
        }
        layers.recheck(lock.ctx.signal).ok_or_else(refuse)?;
    }
    Ok(())
}

fn stable(lock: &Lock, j: &Journal, claims: &[Claim<'_>], consent: bool) -> Outcome<()> {
    j.current(lock)?;
    for claim in claims {
        claim.owns().ok_or_else(refuse)?;
    }
    validate(j)?;
    for source in &j.sources {
        let path = &source.path;
        let entry = j.writes.iter().find(|w| w.before.path == *path);
        if entry.is_some_and(|w| matches!(w.kind, Kind::Layer | Kind::LocalLayer))
            || j.edit(path).is_some() && path.extension().is_some_and(|ext| ext == "yaml")
        {
            continue;
        }
        if j.removed.contains(path) {
            if !inputs::absent(path) {
                return Err(refuse());
            }
            continue;
        }
        let current = FileState::read(path)?;
        let expected = match j.edit(path) {
            Some(edit)
                if (edit.committed || current != edit.before)
                    && !entry.is_some_and(|w| w.kind == Kind::Compose) =>
            {
                &edit.after
            }
            _ => entry.map_or(source, |w| &w.after),
        };
        if !rollback::matches(&current, expected) {
            return Err(j.changed(path)?);
        }
        if j.removable.contains(path) {
            if !consent && lock.ctx.tracked(path) {
                return Err(Failure::Closed(CONSENT));
            }
            let info = path.symlink_metadata().map_err(|_| refuse())?;
            if !info.is_file()
                || info.nlink() != 1
                || info.uid() != unsafe { libc::getuid() }
                || path.canonicalize().ok().as_ref() != Some(path)
            {
                return Err(refuse());
            }
        }
    }
    let (names, overlays) = dotenv::filenames(lock.project.path())?;
    let remaining: Vec<_> = j
        .overlay_names
        .iter()
        .filter(|name| {
            !j.removed
                .contains(&lock.project.path().join(format!(".env.{name}")))
        })
        .collect();
    let unexpected = if j.declared() {
        contract::overlays(lock.project.path(), None)?
            .iter()
            .any(|s| !remaining.contains(&s))
    } else {
        overlays.iter().ne(remaining)
    };
    if unexpected
        || names.contains(".env.state.json")
        || (!inputs::absent(&lock.project.path().join("hack.toml"))
            && !j
                .sources
                .iter()
                .any(|s| s.path == lock.project.path().join("hack.toml") && s.sha256.is_some()))
        || names.iter().any(|name| {
            name.starts_with("hack.env.")
                && !j
                    .sources
                    .iter()
                    .any(|source| source.path == lock.project.path().join(name))
        })
    {
        return Err(refuse());
    }
    j.current(lock)
}

fn remove(lock: &Lock, j: &mut Journal, snapshot: &mut Snapshot, consent: bool) -> Outcome<()> {
    let dirs = locks(lock, j)?;
    let claims = dirs
        .iter()
        .map(|(dir, name)| {
            wait::acquire(dir, name, lock.ctx.signal, storage::WAIT).map_err(|_| refuse())
        })
        .collect::<Outcome<Vec<_>>>()?;
    stable(lock, j, &claims, consent)?;
    delivery(lock, j, snapshot)?;
    stable(lock, j, &claims, consent)?;
    let pending = snapshot.private("cleanup")?;
    j.save(lock, |next| next.state = State::Cleaning)?;
    for path in j.removable.clone() {
        let current = FileState::read(&path)?;
        if !j.sources.iter().any(|s| rollback::matches(&current, s)) {
            return Err(refuse());
        }
        stable(lock, j, &claims, consent)?;
        // Move without replacing anything, then compare the moved inode and
        // bytes again. A concurrent editor never causes a new file to be unlinked.
        let held = rollback::displace(lock.project, &pending, &current)?;
        let name = component(&held)?;
        let info = held.symlink_metadata().map_err(|_| refuse())?;
        let absent = FileState::read(&path)?;
        if absent.sha256.is_some() {
            return Err(refuse());
        }
        snapshot.record(&absent)?;
        j.save(lock, |next| next.removed.push(path))?;
        let expected = FileState {
            path: held.clone(),
            ..current
        };
        if info.nlink() != 1 || FileState::read(&held)? != expected || !pending.names(&name, &info)
        {
            return Err(refuse());
        }
        pending.unlink(&name);
        pending.sync().map_err(|_| refuse())?;
    }
    stable(lock, j, &claims, consent)?;
    j.save(lock, |next| next.state = State::Cleaned)?;
    let _ = payloads::purge(lock);
    Ok(())
}

pub(super) fn apply(
    ctx: &Context,
    cmd: &Invocation,
    prior: Option<&Journal>,
) -> Outcome<io::Result<ExitCode>> {
    // A missing journal has no authorized removal set.
    let prior = prior.ok_or_else(refuse)?;
    match prior.state {
        State::Cleaned => {}
        State::Cleaning => return Err(Failure::Closed(INTERRUPTED)),
        State::Complete => {}
        _ => return Err(Failure::Closed(FINISH)),
    }
    if prior.compose_repair.as_deref() != Some("complete") || prior.writes.iter().any(|w| !w.done) {
        return Err(Failure::Transfer);
    }
    prior.scope(ctx)?;
    storage::locked(ctx, |lock| {
        prior.current(lock)?;
        let mut j = prior.clone();
        let status = if j.state == State::Cleaned {
            "already_cleaned"
        } else {
            validate(&j)?;
            if !j.removed.is_empty() {
                return Err(refuse());
            }
            let consent = cmd.flag("accept-tracked-env-changes");
            if !consent && j.removable.iter().any(|path| ctx.tracked(path)) {
                return Err(Failure::Closed(CONSENT));
            }
            let mut snapshot = Snapshot::load(lock, &j)?;
            if !j.declared() {
                plan::Plan::recover(lock, &j, &snapshot)?;
            }
            if let Err(error) = remove(lock, &mut j, &mut snapshot, consent) {
                if j.state == State::Cleaning {
                    return Err(Failure::Closed(INTERRUPTED));
                }
                return Err(error);
            }
            "cleaned"
        };
        Ok(emit(
            cmd.flag("json"),
            Report {
                status,
                journal_path: &ctx.journal_path,
                manifest_path: &j.manifest_path,
                removed: &j.removed,
            },
        ))
    })
}
