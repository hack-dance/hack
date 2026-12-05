//! Quitting or closing the window with unsaved Config drafts.
//!
//! Drafts live as long as the window, so leaving it is the one moment an
//! edit could be lost. With no dirty draft the app goes at once. Otherwise
//! one prompt names how many files have unsaved changes and offers Save all,
//! Discard and Cancel:
//!
//! - **Cancel** keeps everything and stays.
//! - **Discard** goes without saving. It is the only way a dirty draft is
//!   left behind, and it is the user's choice.
//! - **Save all** opens each dirty file in Config in turn and makes the
//!   ordinary Save, with every guard Save has (trust, discovery, the local
//!   and CLI checks, the disk compare). It goes on to the next file only
//!   when the save left the draft clean. Anything else (an invalid draft, a
//!   change made outside Hack, a refused or raced write, a check that never
//!   answers) stops it there: the quit is cancelled and that file stays open
//!   with its dock saying what's next.
//!
//! `tests/models/tla/config-draft/ConfigDraft.tla` models this for one file
//! (`QuitKeepsEdits`). This module holds only the decisions; the app reads
//! each file's state and performs the effects.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// What the user asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    /// Quit the app (Cmd-Q).
    Quit,
    /// Close the window, which on Linux also quits.
    CloseWindow,
}

/// One dirty file's state, as the Config pane sees it while Save all waits
/// on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    /// Still opening, or a check is still running.
    Waiting,
    /// Save would go ahead now.
    Ready,
    /// No edits left: saved, or nothing to save.
    Clean,
    /// Save can't go ahead without the user (invalid, changed outside Hack,
    /// read-only, untrusted, ...).
    Blocked,
}

/// What the app does next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// Leave now (quit or close the window).
    Go(Intent),
    /// Show the prompt.
    Ask,
    /// Nothing to do: the prompt or Save all is already under way.
    Stay,
    /// Save all: show this file in Config.
    Open(PathBuf),
    /// Save all: save the file that is open.
    Save,
    /// Save all: look again shortly.
    Wait,
    /// Save all stopped at this file; the quit is cancelled.
    Stopped(PathBuf),
}

/// How many looks Save all gives one file to finish opening and checking
/// (the app looks every 100 ms, so about a minute).
pub const MAX_WAITS: u32 = 600;

#[derive(Debug, Default, PartialEq, Eq)]
pub enum Flow {
    #[default]
    Idle,
    /// The prompt is open.
    Asking { intent: Intent, files: usize },
    /// Save all is working through `queue`, one file at a time.
    Saving {
        intent: Intent,
        current: PathBuf,
        queue: VecDeque<PathBuf>,
        attempted: bool,
        waits: u32,
    },
}

impl Flow {
    /// The user asked to quit or close the window. `dirty` is every file with
    /// unsaved edits, in both Config panes.
    pub fn request(&mut self, intent: Intent, dirty: usize) -> Next {
        if *self != Flow::Idle {
            return Next::Stay;
        }
        if dirty == 0 {
            return Next::Go(intent);
        }
        *self = Flow::Asking {
            intent,
            files: dirty,
        };
        Next::Ask
    }

    /// Cancel: nothing changes.
    pub fn cancel(&mut self) {
        if matches!(self, Flow::Asking { .. }) {
            *self = Flow::Idle;
        }
    }

    /// Discard: leave without saving.
    pub fn discard(&mut self) -> Option<Intent> {
        let Flow::Asking { intent, .. } = *self else {
            return None;
        };
        *self = Flow::Idle;
        Some(intent)
    }

    /// Save all, over the files dirty now (the list may have changed while
    /// the prompt was open: an outside change can reload a file).
    pub fn save_all(&mut self, dirty: Vec<PathBuf>) -> Next {
        let Flow::Asking { intent, .. } = *self else {
            return Next::Stay;
        };
        let mut queue: VecDeque<PathBuf> = dirty.into();
        let Some(current) = queue.pop_front() else {
            *self = Flow::Idle;
            return Next::Go(intent);
        };
        *self = Flow::Saving {
            intent,
            current: current.clone(),
            queue,
            attempted: false,
            waits: 0,
        };
        Next::Open(current)
    }

    /// Save all: the open file's state. `remaining_dirty` is every file
    /// still dirty, checked again before leaving, so a file that became
    /// dirty meanwhile is never left behind.
    pub fn step(&mut self, readiness: Readiness, remaining_dirty: &[PathBuf]) -> Next {
        let Flow::Saving {
            intent,
            current,
            queue,
            attempted,
            waits,
        } = self
        else {
            return Next::Stay;
        };
        match readiness {
            Readiness::Clean => {
                let next = queue
                    .pop_front()
                    .or_else(|| remaining_dirty.first().cloned());
                match next {
                    Some(file) => {
                        *current = file.clone();
                        *attempted = false;
                        *waits = 0;
                        Next::Open(file)
                    }
                    None => {
                        let intent = *intent;
                        *self = Flow::Idle;
                        Next::Go(intent)
                    }
                }
            }
            Readiness::Ready if !*attempted => {
                *attempted = true;
                Next::Save
            }
            Readiness::Waiting if !*attempted && *waits < MAX_WAITS => {
                *waits += 1;
                Next::Wait
            }
            // Saved but still dirty, blocked, or a check that never
            // answered: the user decides, in Config.
            _ => {
                let file = current.clone();
                *self = Flow::Idle;
                Next::Stopped(file)
            }
        }
    }

    /// The prompt is open, or Save all is running: the window stays modal.
    pub fn is_active(&self) -> bool {
        *self != Flow::Idle
    }

    /// The file Save all is working on.
    pub fn current(&self) -> Option<&Path> {
        match self {
            Flow::Saving { current, .. } => Some(current),
            _ => None,
        }
    }
}

/// The prompt's title.
pub fn title(files: usize) -> String {
    if files == 1 {
        "1 file has unsaved changes".into()
    } else {
        format!("{files} files have unsaved changes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(name: &str) -> PathBuf {
        PathBuf::from(format!("/work/{name}/.hack/hack.config.json"))
    }

    #[test]
    fn with_no_edits_the_app_goes_at_once() {
        let mut flow = Flow::default();
        assert_eq!(flow.request(Intent::Quit, 0), Next::Go(Intent::Quit));
        assert_eq!(flow, Flow::Idle);
    }

    #[test]
    fn edits_ask_first_and_cancel_keeps_everything() {
        let mut flow = Flow::default();
        assert_eq!(flow.request(Intent::CloseWindow, 2), Next::Ask);
        // A second request while the prompt is open does nothing.
        assert_eq!(flow.request(Intent::Quit, 2), Next::Stay);
        flow.cancel();
        assert_eq!(flow, Flow::Idle);
    }

    #[test]
    fn discard_is_the_only_way_to_leave_with_edits() {
        let mut flow = Flow::default();
        assert_eq!(flow.discard(), None);
        flow.request(Intent::Quit, 1);
        assert_eq!(flow.discard(), Some(Intent::Quit));
        assert_eq!(flow, Flow::Idle);
    }

    #[test]
    fn save_all_saves_each_file_and_goes_only_when_all_are_clean() {
        let mut flow = Flow::default();
        flow.request(Intent::Quit, 2);
        assert_eq!(flow.save_all(vec![p("a"), p("b")]), Next::Open(p("a")));
        assert_eq!(flow.step(Readiness::Waiting, &[p("a"), p("b")]), Next::Wait);
        assert_eq!(flow.step(Readiness::Ready, &[p("a"), p("b")]), Next::Save);
        assert_eq!(flow.step(Readiness::Clean, &[p("b")]), Next::Open(p("b")));
        assert_eq!(flow.step(Readiness::Ready, &[p("b")]), Next::Save);
        assert_eq!(flow.step(Readiness::Clean, &[]), Next::Go(Intent::Quit));
        assert_eq!(flow, Flow::Idle);
    }

    /// The model's QuitKeepsEdits: a save that leaves the draft dirty (an
    /// outside change, a raced write) cancels the quit at that file.
    #[test]
    fn a_save_that_leaves_edits_cancels_the_quit() {
        let mut flow = Flow::default();
        flow.request(Intent::CloseWindow, 1);
        flow.save_all(vec![p("a")]);
        assert_eq!(flow.step(Readiness::Ready, &[p("a")]), Next::Save);
        assert_eq!(
            flow.step(Readiness::Ready, &[p("a")]),
            Next::Stopped(p("a"))
        );
        assert_eq!(flow, Flow::Idle);
        flow.request(Intent::CloseWindow, 1);
        flow.save_all(vec![p("a")]);
        flow.step(Readiness::Ready, &[p("a")]);
        assert_eq!(
            flow.step(Readiness::Blocked, &[p("a")]),
            Next::Stopped(p("a"))
        );
    }

    #[test]
    fn a_blocked_file_stops_save_all_before_any_later_file() {
        let mut flow = Flow::default();
        flow.request(Intent::Quit, 2);
        flow.save_all(vec![p("a"), p("b")]);
        assert_eq!(
            flow.step(Readiness::Blocked, &[p("a"), p("b")]),
            Next::Stopped(p("a"))
        );
        assert_eq!(flow.current(), None);
    }

    #[test]
    fn a_check_that_never_answers_stops_save_all() {
        let mut flow = Flow::default();
        flow.request(Intent::Quit, 1);
        flow.save_all(vec![p("a")]);
        for _ in 0..MAX_WAITS {
            assert_eq!(flow.step(Readiness::Waiting, &[p("a")]), Next::Wait);
        }
        assert_eq!(
            flow.step(Readiness::Waiting, &[p("a")]),
            Next::Stopped(p("a"))
        );
    }

    #[test]
    fn a_file_that_became_dirty_meanwhile_is_saved_before_leaving() {
        let mut flow = Flow::default();
        flow.request(Intent::Quit, 1);
        flow.save_all(vec![p("a")]);
        flow.step(Readiness::Ready, &[p("a")]);
        assert_eq!(flow.step(Readiness::Clean, &[p("c")]), Next::Open(p("c")));
    }

    #[test]
    fn nothing_dirty_any_more_when_save_all_starts_goes_at_once() {
        let mut flow = Flow::default();
        flow.request(Intent::CloseWindow, 1);
        assert_eq!(flow.save_all(Vec::new()), Next::Go(Intent::CloseWindow));
    }

    #[test]
    fn the_title_counts_files() {
        assert_eq!(title(1), "1 file has unsaved changes");
        assert_eq!(title(3), "3 files have unsaved changes");
    }
}
