//! Quarantine a single pinned host directory before removing its known entries.
use super::*;
use std::{
    ffi::CString,
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::Path,
};

pub(super) type FileId = (u64, u64);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    pub directory: FileId,
    pub lock_directory: FileId,
    pub lock: FileId,
    pub files: BTreeMap<String, FileId>,
    /// A relay root's `relay-lifecycle` store, which every bound relay owner
    /// creates and a clean shutdown leaves: its lock and, when one was ever
    /// written, its settled journal. Absent when the root has no such store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<Lifecycle>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Lifecycle {
    pub directory: FileId,
    pub lock: FileId,
    pub journal: Option<FileId>,
}

/// The locks a selection holds: the root's (or `relay-control`'s) and a relay's
/// `relay-lifecycle` lock. Either is absent once retirement has unlinked it.
#[derive(Default)]
pub(super) struct Held {
    pub control: Option<state::Lock>,
    pub lifecycle: Option<state::Lock>,
}

const RELAY_ENTRIES: &[&str] = &["relay-control", "relay-lifecycle"];
const LIFECYCLE_ENTRIES: &[&str] = &["operation.lock", "state.json"];

fn refused() -> CandidateError {
    error(
        "graph_host_root_retirement",
        "Host root ownership or contents changed.",
    )
}

pub(super) fn directory_id(path: &Path) -> Result<FileId, CandidateError> {
    state::check_private_directory(path)?;
    let metadata = fs::symlink_metadata(path).map_err(state::io)?;
    if !metadata.is_dir() {
        return Err(refused());
    }
    Ok((metadata.dev(), metadata.ino()))
}

fn absent(path: &Path) -> Result<bool, CandidateError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(state::io(e)),
    }
}

fn lock_dir(root: &Path, relay: bool) -> PathBuf {
    if relay {
        root.join("relay-control")
    } else {
        root.into()
    }
}

fn only_entry(path: &Path, name: &str) -> Result<(), CandidateError> {
    only_entries(path, &[name])
}

fn only_entries(path: &Path, names: &[&str]) -> Result<(), CandidateError> {
    for entry in fs::read_dir(path).map_err(state::io)?.take(names.len() + 1) {
        let name = entry.map_err(state::io)?.file_name();
        if !names.iter().any(|allowed| name == *allowed) {
            return Err(refused());
        }
    }
    Ok(())
}

fn lifecycle_dir(root: &Path) -> PathBuf {
    root.join("relay-lifecycle")
}

/// A relay lifecycle journal that may be discarded, as the relay owner judges it.
#[cfg(target_os = "macos")]
fn settled_journal(path: &Path) -> Result<Option<FileId>, CandidateError> {
    crate::provider::relay_owner::lifecycle_intent::settled_journal(path)
}

/// Relay owners are macOS-only, so elsewhere no journal can be judged settled.
#[cfg(not(target_os = "macos"))]
fn settled_journal(path: &Path) -> Result<Option<FileId>, CandidateError> {
    if absent(&path.join("state.json"))? && absent(&path.join("state.pending"))? {
        Ok(None)
    } else {
        Err(refused())
    }
}

/// Select a relay root's lifecycle store under its own lock. A held lock means a
/// live owner; an interrupted or unacknowledged journal is evidence to keep.
fn select_lifecycle(root: &Path) -> Result<Option<(Lifecycle, state::Lock)>, CandidateError> {
    let path = lifecycle_dir(root);
    if absent(&path)? {
        return Ok(None);
    }
    let directory = directory_id(&path)?;
    let lock = state::Lock::acquire_existing(&path)?;
    lock.verify_path(&path)?;
    only_entries(&path, LIFECYCLE_ENTRIES)?;
    let journal = settled_journal(&path)?;
    if directory_id(&path)? != directory {
        return Err(refused());
    }
    Ok(Some((
        Lifecycle {
            directory,
            lock: lock.identity()?,
            journal,
        },
        lock,
    )))
}

/// The lifecycle store of an unmoved relay root is still the selected one.
fn lock_lifecycle(
    root: &Path,
    selected: Option<&Lifecycle>,
) -> Result<Option<state::Lock>, CandidateError> {
    let current = select_lifecycle(root)?;
    match (current, selected) {
        (None, None) => Ok(None),
        (Some((current, lock)), Some(selected)) if current == *selected => Ok(Some(lock)),
        _ => Err(refused()),
    }
}

/// Unlink a quarantined relay's lifecycle store. After checking the held lock,
/// remove its settled journal, then the lock, then the directory. Each step
/// checks the recorded identity, so a retry resumes after whichever step an
/// interruption ended.
fn retire_lifecycle(
    target: &Path,
    selection: &Selection,
    held: &Held,
    fault: &dyn Fn(&str) -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    let path = lifecycle_dir(target);
    if absent(&path)? {
        return Ok(());
    }
    let selected = selection.lifecycle.as_ref().ok_or_else(refused)?;
    if directory_id(&path)? != selected.directory {
        return Err(refused());
    }
    only_entries(&path, LIFECYCLE_ENTRIES)?;
    let lock_path = path.join("operation.lock");
    let lock = if absent(&lock_path)? {
        None
    } else {
        let lock = held.lifecycle.as_ref().ok_or_else(refused)?;
        lock.verify_path(&path)?;
        if lock.identity()? != selected.lock {
            return Err(refused());
        }
        Some(lock)
    };
    let journal = path.join("state.json");
    if !absent(&journal)? {
        let expected = selected.journal.ok_or_else(refused)?;
        let metadata = fs::symlink_metadata(&journal).map_err(state::io)?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || (metadata.dev(), metadata.ino()) != expected
        {
            return Err(refused());
        }
        fs::remove_file(&journal).map_err(state::io)?;
        fault("after-journal-unlink")?;
    }
    if lock.is_some() {
        fs::remove_file(lock_path).map_err(state::io)?;
        fault("after-lifecycle-lock-unlink")?;
    }
    fs::remove_dir(&path).map_err(state::io)?;
    fault("after-lifecycle-rmdir")
}

fn inventory_matches(
    path: &Path,
    lock: bool,
    files: &BTreeMap<String, FileId>,
) -> Result<(), CandidateError> {
    for entry in fs::read_dir(path).map_err(state::io)?.take(files.len() + 2) {
        let entry = entry.map_err(state::io)?;
        if lock && entry.file_name() == "operation.lock" {
            continue;
        }
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|name| files.get(name)) else {
            return Err(refused());
        };
        let metadata = fs::symlink_metadata(entry.path()).map_err(state::io)?;
        if metadata.nlink() != 1 || (metadata.dev(), metadata.ino()) != *id {
            return Err(refused());
        }
    }
    Ok(())
}

pub(super) fn select(root: &Path, relay: bool) -> Result<(Selection, Held), CandidateError> {
    let directory = directory_id(root)?;
    let locks = lock_dir(root, relay);
    let lock_directory = directory_id(&locks)?;
    let lock = state::Lock::acquire_existing(&locks)?;
    lock.verify_path(&locks)?;
    if relay {
        only_entries(root, RELAY_ENTRIES)?;
    }
    only_entry(&locks, "operation.lock")?;
    let lifecycle = if relay { select_lifecycle(root)? } else { None };
    if directory_id(root)? != directory || directory_id(&locks)? != lock_directory {
        return Err(refused());
    }
    let (lifecycle, lifecycle_lock) = lifecycle.unzip();
    Ok((
        Selection {
            directory,
            lock_directory,
            lock: lock.identity()?,
            files: BTreeMap::new(),
            lifecycle,
        },
        Held {
            control: Some(lock),
            lifecycle: lifecycle_lock,
        },
    ))
}

pub(super) fn quarantine(root: &Path) -> PathBuf {
    root.with_extension("pruned")
}

fn write_plan(
    journal: &Path,
    plan: &impl Serialize,
    fault: &dyn Fn(&str) -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    state::write_before_rename(journal, plan, &|| fault("before-plan-commit"))?;
    fault("after-plan-commit")
}

fn move_exclusive(root: &Path, target: &Path) -> Result<(), CandidateError> {
    let parent = fs::File::open(root.parent().ok_or_else(refused)?).map_err(state::io)?;
    let name =
        CString::new(root.file_name().ok_or_else(refused)?.as_bytes()).map_err(|_| refused())?;
    let target =
        CString::new(target.file_name().ok_or_else(refused)?.as_bytes()).map_err(|_| refused())?;
    let fd = parent.as_raw_fd();
    // SAFETY: descriptor and NUL-terminated names are held throughout the call.
    #[cfg(target_os = "macos")]
    let result =
        unsafe { libc::renameatx_np(fd, name.as_ptr(), fd, target.as_ptr(), libc::RENAME_EXCL) };
    // SAFETY: descriptor and NUL-terminated names are held throughout the call.
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            fd,
            name.as_ptr(),
            fd,
            target.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result != 0 {
        return Err(state::io(std::io::Error::last_os_error()));
    }
    parent.sync_all().map_err(state::io)
}

pub(super) fn lock_selection(
    root: &Path,
    relay: bool,
    selection: &Selection,
) -> Result<Held, CandidateError> {
    let target = quarantine(root);
    if !absent(&target)? {
        if directory_id(&target)? != selection.directory {
            return Err(refused());
        }
        let locks = lock_dir(&target, relay);
        let control = if absent(&locks.join("operation.lock"))? {
            None
        } else {
            Some(state::Lock::acquire_existing(&locks)?)
        };
        let lifecycle = lifecycle_dir(&target);
        let lifecycle = if relay && !absent(&lifecycle.join("operation.lock"))? {
            Some(state::Lock::acquire_existing(&lifecycle)?)
        } else {
            None
        };
        return Ok(Held { control, lifecycle });
    }
    if absent(root)? {
        return Ok(Held::default());
    }
    let locks = lock_dir(root, relay);
    let lock = state::Lock::acquire_existing(&locks)?;
    lock.verify_path(&locks)?;
    if directory_id(root)? != selection.directory
        || directory_id(&locks)? != selection.lock_directory
        || lock.identity()? != selection.lock
    {
        return Err(refused());
    }
    inventory_matches(&locks, true, &selection.files)?;
    let lifecycle = if relay {
        only_entries(root, RELAY_ENTRIES)?;
        lock_lifecycle(root, selection.lifecycle.as_ref())?
    } else {
        None
    };
    Ok(Held {
        control: Some(lock),
        lifecycle,
    })
}

pub(super) fn retire(
    root: &Path,
    relay: bool,
    selection: &Selection,
    held: &Held,
    fault: &dyn Fn(&str) -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    let lock = held.control.as_ref();
    let target = quarantine(root);
    if absent(&target)? {
        if absent(root)? {
            return Ok(());
        }
        let locks = lock_dir(root, relay);
        let lock = lock.ok_or_else(refused)?;
        lock.verify_path(&locks)?;
        if directory_id(root)? != selection.directory
            || directory_id(&locks)? != selection.lock_directory
            || lock.identity()? != selection.lock
        {
            return Err(refused());
        }
        if relay {
            only_entries(root, RELAY_ENTRIES)?;
            let lifecycle = lifecycle_dir(root);
            match (&selection.lifecycle, absent(&lifecycle)?) {
                (None, true) => {}
                (Some(selected), false) => {
                    let held = held.lifecycle.as_ref().ok_or_else(refused)?;
                    held.verify_path(&lifecycle)?;
                    if directory_id(&lifecycle)? != selected.directory
                        || held.identity()? != selected.lock
                    {
                        return Err(refused());
                    }
                }
                _ => return Err(refused()),
            }
        }
        inventory_matches(&locks, true, &selection.files)?;
        fault("before-move")?;
        move_exclusive(root, &target)?;
        fault("after-move")?;
    }
    if directory_id(&target)? != selection.directory {
        return Err(refused());
    }
    let locks = lock_dir(&target, relay);
    if relay {
        only_entries(&target, RELAY_ENTRIES)?;
    }
    if !absent(&locks)? {
        if directory_id(&locks)? != selection.lock_directory {
            return Err(refused());
        }
        inventory_matches(&locks, true, &selection.files)?;
        for (name, expected) in &selection.files {
            if std::path::Path::new(name)
                .file_name()
                .and_then(|n| n.to_str())
                != Some(name)
            {
                return Err(refused());
            }
            let file = locks.join(name);
            if absent(&file)? {
                continue;
            }
            let metadata = fs::symlink_metadata(&file).map_err(state::io)?;
            if metadata.nlink() != 1 || (metadata.dev(), metadata.ino()) != *expected {
                return Err(refused());
            }
            fs::remove_file(&file).map_err(state::io)?;
            fault("after-evidence-unlink")?;
        }
        let lock_path = locks.join("operation.lock");
        if !absent(&lock_path)? {
            let lock = lock.ok_or_else(refused)?;
            lock.verify_path(&locks)?;
            if lock.identity()? != selection.lock {
                return Err(refused());
            }
            fs::remove_file(lock_path).map_err(state::io)?;
            fault("after-lock-unlink")?;
        }
        if relay {
            fs::remove_dir(&locks).map_err(state::io)?;
            fault("after-control-rmdir")?;
        }
    }
    if relay {
        retire_lifecycle(&target, selection, held, fault)?;
    }
    fs::remove_dir(&target).map_err(state::io)?;
    fs::File::open(target.parent().ok_or_else(refused)?)
        .and_then(|directory| directory.sync_all())
        .map_err(state::io)?;
    fault("after-remove")
}

#[cfg(target_os = "macos")]
mod entry;
#[cfg(target_os = "macos")]
pub(super) use entry::record_relay;
#[cfg(target_os = "macos")]
pub use entry::retire_pruned;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_at_each_filesystem_boundary() {
        for boundary in [
            "before-move",
            "after-move",
            "after-lock-unlink",
            "after-control-rmdir",
            "after-remove",
        ] {
            let fixture = crate::provider::graph::tests::Fixture::new();
            let root = fixture.0.join("relay");
            let directory = lock_dir(&root, true);
            let (selected, lock) = {
                let initial = state::Lock::acquire(&directory).unwrap();
                drop(initial);
                select(&root, true).unwrap()
            };
            assert!(
                retire(&root, true, &selected, &lock, &|point| {
                    if point == boundary {
                        Err(refused())
                    } else {
                        Ok(())
                    }
                })
                .is_err(),
                "{boundary}"
            );
            drop(lock);
            let resumed = lock_selection(&root, true, &selected).unwrap();
            retire(&root, true, &selected, &resumed, &|_| Ok(())).unwrap();
            assert!(!root.exists() && !quarantine(&root).exists());
        }
    }

    /// The layout a clean relay shutdown leaves: `relay-control` and the
    /// `relay-lifecycle` store every bound relay owner opens.
    fn relay_with_lifecycle(fixture: &crate::provider::graph::tests::Fixture) -> PathBuf {
        let root = fixture.0.join("relay");
        drop(state::Lock::acquire(&lock_dir(&root, true)).unwrap());
        drop(state::Lock::acquire(&lifecycle_dir(&root)).unwrap());
        root
    }

    #[test]
    fn relay_lifecycle_store_is_retired_with_retry_at_each_boundary() {
        for boundary in [
            "before-move",
            "after-move",
            "after-control-rmdir",
            "after-lifecycle-lock-unlink",
            "after-lifecycle-rmdir",
            "after-remove",
        ] {
            let fixture = crate::provider::graph::tests::Fixture::new();
            let root = relay_with_lifecycle(&fixture);
            let (selected, held) = select(&root, true).unwrap();
            assert!(
                selected
                    .lifecycle
                    .as_ref()
                    .is_some_and(|l| l.journal.is_none())
            );
            assert!(
                retire(&root, true, &selected, &held, &|point| {
                    if point == boundary {
                        Err(refused())
                    } else {
                        Ok(())
                    }
                })
                .is_err(),
                "{boundary}"
            );
            drop(held);
            let resumed = lock_selection(&root, true, &selected).unwrap();
            retire(&root, true, &selected, &resumed, &|_| Ok(())).unwrap();
            assert!(!root.exists() && !quarantine(&root).exists(), "{boundary}");
        }
    }

    #[test]
    fn live_changed_or_unsettled_relay_lifecycle_store_is_preserved() {
        // A live owner holds the lifecycle lock.
        let fixture = crate::provider::graph::tests::Fixture::new();
        let root = relay_with_lifecycle(&fixture);
        let live = state::Lock::acquire_existing(&lifecycle_dir(&root)).unwrap();
        assert!(select(&root, true).is_err());
        drop(live);
        // Unknown contents, a pending write or a malformed journal stay.
        for name in ["unknown", "state.pending", "state.json"] {
            let fixture = crate::provider::graph::tests::Fixture::new();
            let root = relay_with_lifecycle(&fixture);
            let path = lifecycle_dir(&root).join(name);
            fs::write(&path, "retain").unwrap();
            assert!(select(&root, true).is_err(), "{name}");
            assert_eq!(fs::read(&path).unwrap(), b"retain");
        }
        // A store created or replaced after selection blocks the move.
        let fixture = crate::provider::graph::tests::Fixture::new();
        let root = fixture.0.join("relay");
        drop(state::Lock::acquire(&lock_dir(&root, true)).unwrap());
        let (selected, held) = select(&root, true).unwrap();
        assert!(selected.lifecycle.is_none());
        drop(held);
        drop(state::Lock::acquire(&lifecycle_dir(&root)).unwrap());
        assert!(lock_selection(&root, true, &selected).is_err());
        assert!(lifecycle_dir(&root).join("operation.lock").exists());
    }

    #[test]
    fn interrupted_decision_leaves_the_original_and_a_retryable_plan() {
        for point in ["before-plan-commit", "after-plan-commit"] {
            let fixture = crate::provider::graph::tests::Fixture::new();
            let root = fixture.0.join("foreground");
            let journal = fixture.0.join("selection.json");
            drop(state::Lock::acquire(&root).unwrap());
            let (selection, lock) = select(&root, false).unwrap();
            assert!(
                write_plan(&journal, &selection, &|phase| {
                    if phase == point {
                        Err(refused())
                    } else {
                        Ok(())
                    }
                })
                .is_err()
            );
            assert!(root.exists());
            assert!(!quarantine(&root).exists());
            drop(lock);
            if !journal.exists() {
                super::super::journal::retain_file(
                    &fixture.0,
                    "selection.pending",
                    "recovery",
                    8192,
                )
                .unwrap();
                write_plan(&journal, &selection, &|_| Ok(())).unwrap();
            }
            let durable: Selection = state::read(&journal).unwrap();
            let lock = lock_selection(&root, false, &durable).unwrap();
            retire(&root, false, &durable, &lock, &|_| Ok(())).unwrap();
            assert!(!root.exists());
        }
    }

    #[test]
    fn partial_evidence_unlink_retries_against_the_same_inventory() {
        let fixture = crate::provider::graph::tests::Fixture::new();
        let root = fixture.0.join("foreground");
        drop(state::Lock::acquire(&root).unwrap());
        let (mut selection, lock) = select(&root, false).unwrap();
        for name in ["owner-a.retired.json", "retirement-a.json"] {
            let path = root.join(name);
            fs::write(&path, "fixture").unwrap();
            let metadata = fs::symlink_metadata(path).unwrap();
            selection
                .files
                .insert(name.into(), (metadata.dev(), metadata.ino()));
        }
        assert!(
            retire(&root, false, &selection, &lock, &|phase| {
                if phase == "after-evidence-unlink" {
                    Err(refused())
                } else {
                    Ok(())
                }
            })
            .is_err()
        );
        drop(lock);
        let lock = lock_selection(&root, false, &selection).unwrap();
        retire(&root, false, &selection, &lock, &|_| Ok(())).unwrap();
        assert!(!quarantine(&root).exists());
    }

    #[test]
    fn held_lock_and_unknown_contents_refuse_selection() {
        let fixture = crate::provider::graph::tests::Fixture::new();
        let root = fixture.0.join("foreground");
        let lock = state::Lock::acquire(&root).unwrap();
        assert!(select(&root, false).is_err());
        drop(lock);
        fs::write(root.join("owner.json"), "retain").unwrap();
        assert!(select(&root, false).is_err());
        assert_eq!(fs::read(root.join("owner.json")).unwrap(), b"retain");
    }

    #[test]
    fn replacement_at_original_or_quarantine_survives() {
        let fixture = crate::provider::graph::tests::Fixture::new();
        let root = fixture.0.join("foreground");
        drop(state::Lock::acquire(&root).unwrap());
        let (selected, lock) = select(&root, false).unwrap();
        drop(lock);
        fs::rename(&root, fixture.0.join("original")).unwrap();
        drop(state::Lock::acquire(&root).unwrap());
        assert!(lock_selection(&root, false, &selected).is_err());
        fs::create_dir(quarantine(&root)).unwrap();
        fs::write(quarantine(&root).join("control"), "preserve").unwrap();
        assert!(lock_selection(&root, false, &selected).is_err());
        assert!(root.join("operation.lock").exists());
        assert!(quarantine(&root).join("control").exists());
    }
}
