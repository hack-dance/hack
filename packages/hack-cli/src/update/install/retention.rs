//! Only the v1 upgrade owner may reclaim a stage or a backup. Verify the
//! marker against its private directory, installation and complete tree.
use super::{
    Error, Request, Result,
    files::{CHANGED, Stamp, part, present},
};
use crate::{
    output,
    saved::{Directory, Record},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    fs::{File, OpenOptions, Permissions},
    os::fd::AsRawFd,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(super) const STAGE: &str = ".hack-update-stage-";
pub(super) const BACKUP: &str = ".hack-update-backup-";
pub(super) const MANIFEST: &str = "hack.update-backup/v1";
const MARKER: &str = "hack.update-stage/v1";
const DAY: i64 = 86400;
const LIMIT: usize = 65536;

#[derive(Serialize)]
pub(in crate::update) struct Warning {
    pub dir: PathBuf,
    pub reason: String,
}

fn named(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|n| n.len() == 6 && n.bytes().all(|b| b.is_ascii_alphanumeric()))
}

pub(super) fn identity(dir: &Directory, binary: &Path, backup: bool) -> Result<Value> {
    dir.check().ok_or(CHANGED)?;
    let m = dir.path().symlink_metadata()?;
    Ok(
        json!({"schema":if backup{MANIFEST}else{MARKER},"binary":binary,"uid":m.uid(),"device":m.dev(),"inode":m.ino()}),
    )
}

fn known(name: &str, backup: bool) -> bool {
    if matches!(
        name,
        "hack" | "hack-config-compiler" | "hack-lifecycle-supervisor" | "hack-cli-compat"
    ) {
        return true;
    }
    if backup {
        matches!(name, "manifest.json" | "assets" | "new-assets")
    } else {
        matches!(
            name,
            "stage.json"
                | "rollback"
                | "rollback-compiler"
                | "rollback-supervisor"
                | "rollback-compat"
        )
    }
}

/// Keep a list of the exact names to be removed. A new unrecognized entry
/// prevents rmdir and is never swept by recursive deletion.
fn inventory(dir: &Directory, backup: bool) -> Option<Vec<(PathBuf, Stamp)>> {
    dir.check()?;
    let uid = dir.path().symlink_metadata().ok()?.uid();
    let mut items = Vec::new();
    for entry in walkdir::WalkDir::new(dir.path())
        .follow_root_links(false)
        .min_depth(1)
    {
        let e = entry.ok()?;
        let m = e.path().symlink_metadata().ok()?;
        if m.uid() != uid || !(m.is_file() || m.is_dir()) {
            return None;
        }
        if e.depth() == 1 {
            let name = e.file_name().to_str()?;
            if !known(name, backup) || m.is_dir() != matches!(name, "assets" | "new-assets") {
                return None;
            }
        }
        items.push((e.into_path(), Stamp::of(&m)))
    }
    dir.check()?;
    Some(items)
}

fn held(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path)?)
}

pub(super) fn discard(parent: &Directory, dir: &Directory, backup: bool) -> Result<()> {
    let mut items = inventory(dir, backup).ok_or(CHANGED)?;
    // Keep the ownership record until all payload entries have gone.
    let marker = dir.path().join(if backup {
        "manifest.json"
    } else {
        "stage.json"
    });
    items.sort_by_key(|(path, _)| path != &marker);
    let mut dirs = std::collections::BTreeMap::new();
    dirs.insert(dir.path(), Stamp::of(&dir.path().symlink_metadata()?));
    for (path, stamp) in &items {
        if !stamp.directory() {
            continue;
        }
        dir.check().ok_or(CHANGED)?;
        let file = held(path)?;
        if stamp != &Stamp::of(&file.metadata()?) {
            return Err(CHANGED.into());
        }
        if stamp.mode() & 0o700 != 0o700 {
            file.set_permissions(Permissions::from_mode(stamp.mode() | 0o700))?;
        }
        dirs.insert(path.as_path(), stamp.clone());
    }
    for (path, stamp) in items.iter().rev() {
        parent.check().ok_or(CHANGED)?;
        dir.check().ok_or(CHANGED)?;
        let base = path.parent().ok_or(CHANGED)?;
        let pinned = held(base)?;
        if !dirs
            .get(base)
            .ok_or(CHANGED)?
            .same_directory(&pinned.metadata()?)
        {
            return Err(CHANGED.into());
        }
        let name = part(path)?;
        let flags = if stamp.directory() {
            if !stamp.same_directory(&path.symlink_metadata()?) {
                return Err(CHANGED.into());
            }
            libc::AT_REMOVEDIR
        } else {
            stamp.verify(path)?;
            0
        };
        // SAFETY: one NUL-terminated child component, pinned parent. A
        // concurrent addition prevents directory removal, it is never swept.
        if unsafe { libc::unlinkat(pinned.as_raw_fd(), name.as_ptr(), flags) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    parent.retire_child(dir).ok_or_else(|| CHANGED.into())
}

struct Owned {
    dir: Directory,
    record: Record,
    phase: String,
    previous: bool,
    created: Option<i64>,
    completed: Option<i64>,
}
fn timestamp(raw: &Value) -> Option<i64> {
    Some(
        OffsetDateTime::parse(raw.as_str()?, &Rfc3339)
            .ok()?
            .unix_timestamp(),
    )
}

fn inspect(req: &Request<'_>, path: &Path, backup: bool) -> Option<Owned> {
    let dir = Directory::hold(path, true)?;
    if path.symlink_metadata().ok()?.mode() & 0o7777 != 0o700 {
        return None;
    }
    let expected = identity(&dir, req.binary, backup).ok()?;
    let (name, limit) = if backup {
        ("manifest.json", LIMIT)
    } else {
        ("stage.json", 4096)
    };
    let record = Record::read(&path.join(name), limit)?;
    if record.observed().mode() & 0o7777 != 0o600 {
        return None;
    }
    let raw: Value = serde_json::from_slice(record.contents()).ok()?;
    for (key, value) in expected.as_object()? {
        if raw[key] != *value {
            return None;
        }
    }
    let phase = if backup {
        if raw["assets"].as_str() != req.assets.to_str() {
            return None;
        }
        match raw["status"].as_str()? {
            s @ ("staging" | "assets-displaced" | "assets-published" | "complete"
            | "rollback-uncertain") => s,
            _ => return None,
        }
    } else {
        "stage"
    };
    inventory(&dir, backup)?;
    record.unchanged()?;
    Some(Owned {
        dir,
        record,
        phase: phase.into(),
        previous: present(&path.join("assets")).ok()?.is_some(),
        created: timestamp(&raw["createdAt"]),
        completed: timestamp(&raw["completedAt"]),
    })
}

fn list(req: &Request<'_>, parent: &Directory, backup: bool) -> Result<Vec<Owned>> {
    let mut result = Vec::new();
    for entry in parent.path().read_dir()? {
        let e = entry?;
        if e.file_name()
            .to_str()
            .is_some_and(|n| named(n, if backup { BACKUP } else { STAGE }))
            && let Some(owned) = inspect(req, &e.path(), backup)
        {
            result.push(owned)
        }
    }
    parent.check().ok_or(CHANGED)?;
    Ok(result)
}

pub(super) fn recover(req: &Request<'_>, bin: &Directory, assets: &Directory) -> Result<()> {
    for stage in list(req, bin, false)? {
        stage.record.unchanged().ok_or(CHANGED)?;
        discard(bin, &stage.dir, false)?;
    }
    if present(req.assets)?.is_some() {
        return Ok(());
    }
    let candidates = list(req, assets, true)?
        .into_iter()
        .filter(|entry| entry.phase == "assets-displaced" && entry.previous)
        .collect::<Vec<_>>();
    let saved=match &candidates[..]{
   []=>return Ok(()),
   [one]=>one,
   _=>return Err(format!("Multiple interrupted update backups hold displaced assets. Inspect and restore {} before retrying.",super::super::visible(req.assets)).into()),
 };
    saved.record.unchanged().ok_or(CHANGED)?;
    let old = saved.dir.path().join("assets");
    let state = Stamp::of(&old.symlink_metadata()?);
    if !state.directory() {
        return Err(CHANGED.into());
    }
    saved.dir.move_exclusive(c"assets",assets,&part(req.assets)?).map_err(|_|Error::from("Assets target reappeared during interrupted update recovery; refusing to overwrite."))?;
    state.verify(req.assets)?;
    saved.dir.sync()?;
    assets.sync()?;
    Ok(())
}

/// Called only after validating the current assets tree, including any
/// installed links which could point back into the oldest backup.
pub(super) fn reclaim(req: &Request<'_>, parent: &Directory, live: bool) -> Result<Vec<Warning>> {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let mut complete = Vec::new();
    let mut old = Vec::new();
    for entry in list(req, parent, true)? {
        if entry.previous && (!live || entry.phase == "assets-displaced") {
            continue;
        }
        match entry.phase.as_str() {
            "complete" => {
                if let Some(last) = entry.completed.filter(|t| *t <= now) {
                    complete.push((last, entry))
                }
            }
            "staging" | "assets-published" | "assets-displaced"
                if entry.created.is_some_and(|t| t <= now - DAY) =>
            {
                old.push(entry)
            }
            _ => (),
        }
    }
    complete.sort_by(|(at, a), (bt, b)| {
        Reverse(at).cmp(&Reverse(bt)).then_with(|| {
            output::locale_cmp(
                &b.dir.path().to_string_lossy(),
                &a.dir.path().to_string_lossy(),
            )
        })
    });
    old.extend(
        complete
            .into_iter()
            .skip(2)
            .filter_map(|(t, e)| (t <= now - 7 * DAY).then_some(e)),
    );
    let mut warnings = vec![];
    for entry in old {
        if entry.record.unchanged().is_none() || discard(parent, &entry.dir, true).is_err() {
            warnings.push(Warning {
                dir: entry.dir.path().into(),
                reason: "Failed to reclaim backup.".into(),
            })
        }
    }
    Ok(warnings)
}
