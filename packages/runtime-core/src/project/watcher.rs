//! Native filesystem notifications coalesce into one bounded rescan signal.
//! On macOS a silent FSEvents stream also wakes the bounded inventory path.
use super::{problem, source};
use crate::CandidateError;
use notify::{Event, RecommendedWatcher, Watcher};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
};
use std::time::{Duration, Instant};
use std::{cell::Cell, path::Path};

pub struct SourceWatcher {
    _watcher: RecommendedWatcher,
    pending: PendingChanges,
}

/// Maximum idle wait for the macOS source inventory. Native events still wake immediately.
pub const FSEVENTS_SILENCE_INTERVAL: Duration = Duration::from_secs(15);

struct PendingChanges {
    changes: Receiver<()>,
    must_reconcile: Arc<AtomicBool>,
    silence: Option<SilenceTimer>,
}

struct SilenceTimer {
    interval: Duration,
    deadline: Cell<Option<Instant>>,
}

impl SilenceTimer {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            deadline: Cell::new(Some(Instant::now() + interval)),
        }
    }

    fn remaining(&self) -> Duration {
        let now = Instant::now();
        // After a wake, allow a full idle interval when the consumer resumes.
        // A slow scan must not immediately trigger another scan. Short caller
        // timeouts, however, must not postpone reconciliation indefinitely.
        let deadline = self.deadline.get().unwrap_or_else(|| {
            let deadline = now + self.interval;
            self.deadline.set(Some(deadline));
            deadline
        });
        deadline.saturating_duration_since(now)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Change {
    pub reconcile_required: bool,
    pub after_silence: bool,
}

fn signal_change(
    event: &notify::Result<Event>,
    watched_root: &Path,
    fault: &AtomicBool,
    sender: &SyncSender<()>,
) -> bool {
    let relevant = match event {
        Ok(event) => {
            if event.need_rescan() {
                fault.store(true, Ordering::Release);
            }
            event.need_rescan()
                || event.paths.iter().any(|path| {
                    path.strip_prefix(watched_root)
                        .is_ok_and(|relative| !source::excluded(relative))
                })
        }
        Err(_) => {
            fault.store(true, Ordering::Release);
            true
        }
    };
    if relevant {
        // A full slot already promises a fresh inventory; coalescing does not lose paths.
        let _ = sender.try_send(());
    }
    relevant
}

// Register the root and its parent in one FSEvents stream, and require the
// backend to confirm stream startup before the caller can mutate the tree.
#[cfg(target_os = "macos")]
fn register_paths(watcher: &mut RecommendedWatcher, root: &Path) -> Result<(), CandidateError> {
    let mut paths = vec![notify::PathOp::watch_recursive(root)];
    if let Some(parent) = root.parent() {
        paths.push(notify::PathOp::watch_non_recursive(parent));
    }
    watcher.update_paths(paths).map_err(|_| {
        problem(
            "source_watch",
            "Cannot start the native source watch stream.",
        )
    })
}

#[cfg(not(target_os = "macos"))]
fn register_paths(watcher: &mut RecommendedWatcher, root: &Path) -> Result<(), CandidateError> {
    watcher
        .watch(root, notify::RecursiveMode::Recursive)
        .map_err(|_| {
            problem(
                "source_watch",
                "Cannot establish the native source watcher.",
            )
        })?;
    if let Some(parent) = root.parent() {
        watcher
            .watch(parent, notify::RecursiveMode::NonRecursive)
            .map_err(|_| problem("source_watch", "Cannot observe source-root replacement."))?;
    }
    Ok(())
}

impl SourceWatcher {
    pub fn new(project: &Path) -> Result<Self, CandidateError> {
        Self::with_observer(project, |_, _| {})
    }

    /// Observe the backend's translated events and whether each woke (or coalesced
    /// into a pending wake for) the consumer. The normal watch keeps no event log.
    pub fn with_observer(
        project: &Path,
        mut observe: impl FnMut(&notify::Result<Event>, bool) + Send + 'static,
    ) -> Result<Self, CandidateError> {
        let root = project
            .canonicalize()
            .map_err(|_| problem("source_watch", "Cannot resolve the source watch root."))?;
        let (sender, changes) = mpsc::sync_channel(1);
        let must_reconcile = Arc::new(AtomicBool::new(false));
        let fault = must_reconcile.clone();
        let watched_root = root.clone();
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            let relevant = signal_change(&event, &watched_root, &fault, &sender);
            observe(&event, relevant);
        })
        .map_err(|_| {
            problem(
                "source_watch",
                "Native filesystem notification setup failed.",
            )
        })?;
        register_paths(&mut watcher, &root)?;
        Ok(Self {
            _watcher: watcher,
            pending: PendingChanges {
                changes,
                must_reconcile,
                silence: cfg!(target_os = "macos")
                    .then(|| SilenceTimer::new(FSEVENTS_SILENCE_INTERVAL)),
            },
        })
    }

    pub fn wait(&self, timeout: Duration) -> Result<Option<Change>, CandidateError> {
        self.pending.wait(timeout)
    }
}

impl PendingChanges {
    fn wait(&self, timeout: Duration) -> Result<Option<Change>, CandidateError> {
        let silence_in = self.silence.as_ref().map(SilenceTimer::remaining);
        let wait = silence_in.map_or(timeout, |idle| idle.min(timeout));
        let after_silence = match self.changes.recv_timeout(wait) {
            Ok(()) => false,
            Err(RecvTimeoutError::Timeout) if silence_in.is_some_and(|idle| idle <= timeout) => {
                true
            }
            Err(RecvTimeoutError::Timeout) => return Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                return Err(problem(
                    "source_watch",
                    "Native source watcher disconnected.",
                ));
            }
        };
        if let Some(timer) = &self.silence {
            timer.deadline.set(None);
        }
        if after_silence {
            // Leave any raced native fault and its queued wake intact.
            return Ok(Some(Change {
                reconcile_required: true,
                after_silence,
            }));
        }
        // Settle editor rename/write bursts, bounded even under a continuously busy producer.
        let deadline = Instant::now() + Duration::from_millis(250);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match self
                .changes
                .recv_timeout(remaining.min(Duration::from_millis(40)))
            {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(problem(
                        "source_watch",
                        "Native source watcher disconnected.",
                    ));
                }
            }
        }
        Ok(Some(Change {
            after_silence,
            reconcile_required: self.must_reconcile.swap(false, Ordering::AcqRel),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::{EventKind, event::Flag};

    #[test]
    fn registered_silent_stream_delivers_changed_inventory() {
        use crate::project::snapshot;
        use std::fs;
        let root = crate::test_root::private_test_root(&std::env::temp_dir(), "silent-stream");
        let capture = || {
            let envs = Default::default();
            let selection = source::inventory(&root, &envs, &mut vec![]).unwrap();
            snapshot::capture(&root, &envs, &selection.metadata_sha256).unwrap()
        };
        let before = capture();
        // Keep the registered producer alive but deliver no callback at all.
        let (stream, changes) = mpsc::sync_channel(1);
        let pending = PendingChanges {
            changes,
            must_reconcile: Arc::new(AtomicBool::new(false)),
            silence: Some(SilenceTimer::new(Duration::from_millis(10))),
        };
        fs::write(root.join("missed.txt"), b"new bytes").unwrap();
        let wake = pending
            .wait(Duration::from_secs(1))
            .unwrap()
            .expect("silence must wake capture");
        assert!(wake.after_silence && wake.reconcile_required);
        let recovered = capture();
        assert_ne!(before.receipt().revision, recovered.receipt().revision);
        assert!(
            recovered
                .files()
                .any(|(entry, bytes)| entry.path == "missed.txt" && bytes == b"new bytes")
        );
        drop(stream);
        assert_eq!(
            pending.wait(Duration::ZERO).unwrap_err().code,
            "source_watch"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn short_waits_preserve_the_idle_deadline_and_a_queued_edit_wins() {
        let (stream, changes) = mpsc::sync_channel(1);
        let timer = SilenceTimer::new(Duration::from_secs(3600));
        let initial = timer.deadline.get();
        let pending = PendingChanges {
            changes,
            must_reconcile: Arc::new(AtomicBool::new(false)),
            silence: Some(timer),
        };
        let timer = pending.silence.as_ref().unwrap();
        assert!(pending.wait(Duration::ZERO).unwrap().is_none());
        assert_eq!(timer.deadline.get(), initial);
        timer.deadline.set(Some(Instant::now()));
        stream.send(()).unwrap();
        let edit = pending.wait(Duration::ZERO).unwrap().unwrap();
        assert!(!edit.after_silence && !edit.reconcile_required);
        // Resuming the wait arms a fresh interval after a delivered inventory.
        assert!(pending.wait(Duration::ZERO).unwrap().is_none());
        assert!(timer.deadline.get().unwrap() > initial.unwrap());
        for _ in 0..2 {
            timer.deadline.set(Some(Instant::now()));
            assert!(pending.wait(Duration::ZERO).unwrap().unwrap().after_silence);
            assert!(pending.wait(Duration::ZERO).unwrap().is_none());
        }
    }

    #[test]
    fn fsevents_ancestor_drop_wakes_idle_and_pending_inventories() {
        let root = Path::new("/source");
        for info in [
            None,
            Some("rescan: user dropped"),
            Some("rescan: kernel dropped"),
        ] {
            // notify translates MustScanSubDirs into Rescan and attaches the drop cause.
            // FSEvents may report this at an ancestor outside the watched subtree.
            let mut drop = Event::new(EventKind::Other)
                .set_flag(Flag::Rescan)
                .add_path(Path::new("/").to_path_buf());
            if let Some(info) = info {
                drop = drop.set_info(info);
            }
            let drop = Ok(drop);
            for pending in [false, true] {
                let (sender, changes) = mpsc::sync_channel(1);
                let fault = AtomicBool::new(false);
                if pending {
                    let edit = Event::new(EventKind::Any).add_path(root.join("changed.txt"));
                    signal_change(&Ok(edit), root, &fault, &sender);
                }
                assert!(signal_change(&drop, root, &fault, &sender));
                changes.try_recv().unwrap();
                assert!(fault.load(Ordering::Acquire));
            }
        }
    }

    #[test]
    fn overflow_and_errors_survive_a_full_notification_slot() {
        let root = Path::new("/source");
        let (sender, changes) = mpsc::sync_channel(1);
        let fault = AtomicBool::new(false);
        let event = || Event::new(EventKind::Any).add_path(root.join("changed.txt"));
        for _ in 0..100_000 {
            signal_change(&Ok(event()), root, &fault, &sender);
        }
        assert!(!fault.load(Ordering::Acquire));
        signal_change(
            &Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)),
            root,
            &fault,
            &sender,
        );
        assert!(fault.swap(false, Ordering::AcqRel));
        changes.try_recv().unwrap();
        assert!(matches!(changes.try_recv(), Err(mpsc::TryRecvError::Empty)));
        signal_change(&Ok(event()), root, &fault, &sender);
        signal_change(
            &Err(notify::Error::generic("injected watcher error")),
            root,
            &fault,
            &sender,
        );
        assert!(fault.swap(false, Ordering::AcqRel));
        changes.try_recv().unwrap();
        assert!(matches!(changes.try_recv(), Err(mpsc::TryRecvError::Empty)));
    }

    #[test]
    fn excluded_changes_are_quiet_but_pathless_rescan_wakes_the_consumer() {
        let root = Path::new("/source");
        let (sender, changes) = mpsc::sync_channel(1);
        let fault = AtomicBool::new(false);
        for path in [
            root.join("node_modules/ignored"),
            Path::new("/other/file").into(),
        ] {
            signal_change(
                &Ok(Event::new(EventKind::Any).add_path(path)),
                root,
                &fault,
                &sender,
            );
        }
        assert!(matches!(changes.try_recv(), Err(mpsc::TryRecvError::Empty)));
        signal_change(
            &Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)),
            root,
            &fault,
            &sender,
        );
        changes.try_recv().unwrap();
        assert!(fault.load(Ordering::Acquire));
    }
}
