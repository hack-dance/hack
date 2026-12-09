use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use gpui_kit::{Context, Task, div, prelude::*};
use hack_desktop_core::git_changes::{ChangedFile, Changes, REFUSED};
use hack_desktop_ui::{
    components::{StyledExt as _, Ui, action_button},
    icons::Glyph,
    tokens::{space, text},
};

use crate::view::HackApp;

/// Git status of one checkout's Hack files, read once and shared by
/// everything that shows it: the Config tab's tag, Config › Not committed,
/// the file header and the Files panel's "edited" marks.
#[derive(Default)]
pub(crate) struct ChangesPane {
    /// The checkout `result` describes.
    root: Option<PathBuf>,
    result: Option<Result<Changes, &'static str>>,
    /// The last result for each other checkout read in this window, so
    /// going back to one shows it while it is read again.
    earlier: HashMap<PathBuf, Result<Changes, &'static str>>,
    pending: Option<Task<()>>,
    /// Another read was asked for while one ran (after a save, or for
    /// another checkout); it runs when this one ends.
    again: bool,
}

impl ChangesPane {
    /// Git status for `root`, once read: the current checkout's or the last
    /// one kept for another.
    fn for_root(&self, root: &Path) -> Option<&Result<Changes, &'static str>> {
        if self.root.as_deref() == Some(root) {
            self.result.as_ref()
        } else {
            self.earlier.get(root)
        }
    }

    /// Uncommitted Hack files in `root`. The Config tab's count and Config ›
    /// Not committed both come from here, over the one shared read, so they
    /// can't disagree.
    pub(crate) fn count_for(&self, root: &Path) -> usize {
        self.for_root(root)
            .and_then(|result| result.as_ref().ok())
            .map_or(0, |changes| changes.files.len())
    }
}

impl HackApp {
    pub(crate) fn reset_changes(&mut self, cx: &mut Context<Self>) {
        self.changes = ChangesPane::default();
        self.read_changes(cx);
    }

    /// The checkout whose Hack files the window is about: on the Config tab
    /// the one Config edits (it can be a worktree picked there), otherwise
    /// the selected instance's.
    pub(crate) fn changes_root(&self) -> Option<PathBuf> {
        if self.tab == crate::config_view::TAB
            && let Some(root) = self.config_root()
        {
            return Some(root);
        }
        self.selected_root().map(|(root, _)| root)
    }

    /// Read Git status for [`Self::changes_root`]. A read asked for while
    /// one runs happens right after it, so a save is never missed; the last
    /// result for the same checkout stays shown meanwhile.
    pub(crate) fn read_changes(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.changes_root() else {
            return;
        };
        if !self.live {
            return;
        }
        if self.changes.pending.is_some() {
            self.changes.again = true;
            return;
        }
        if self.changes.root.as_ref() != Some(&root) {
            if let (Some(old), Some(result)) =
                (self.changes.root.take(), self.changes.result.take())
            {
                self.changes.earlier.insert(old, result);
            }
            self.changes.result = self.changes.earlier.remove(&root);
            self.changes.root = Some(root.clone());
        }
        self.changes.pending = Some(cx.spawn(async move |this, cx| {
            let status = cx
                .background_executor()
                .spawn({
                    let root = root.clone();
                    async move { Changes::read(&root) }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.changes.pending = None;
                if this.changes.root.as_ref() == Some(&root) {
                    this.changes.result = Some(status);
                }
                // Asked again meanwhile, or the window moved to another
                // checkout: this result may be stale or for the wrong one.
                let again = std::mem::take(&mut this.changes.again);
                if again || this.changes_root().as_ref() != Some(&root) {
                    this.read_changes(cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Git status for `root`, if the shared read is for that checkout and
    /// has finished.
    pub(crate) fn changes_for(&self, root: &Path) -> Option<&Result<Changes, &'static str>> {
        self.changes.for_root(root)
    }

    /// A read of the shared Git status is running.
    pub(crate) fn changes_reading(&self) -> bool {
        self.changes.pending.is_some()
    }

    /// Paths of Hack files with uncommitted changes in the selected
    /// instance's checkout, relative to it.
    pub(crate) fn changes_files(&self) -> Vec<String> {
        self.selected_root()
            .and_then(|(root, _)| self.changes_for(&root).and_then(|r| r.as_ref().ok()))
            .map(|report| report.files.iter().map(|f| f.path.clone()).collect())
            .unwrap_or_default()
    }

    /// Hack files with uncommitted changes in [`Self::changes_root`], once
    /// Git status was read.
    pub(crate) fn changes_count(&self) -> usize {
        self.changes_root()
            .map_or(0, |root| self.changes.count_for(&root))
    }

    pub(crate) fn changes_view(&self, ui: &Ui, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui.p;
        let check = self.live && self.changes.pending.is_none() && self.selected_root().is_some();
        let mut button = action_button("check-git", Glyph::Restart, "Check again", check, ui);
        if check {
            button = button.on_click(cx.listener(|this, _, _, cx| this.read_changes(cx)));
        }
        let heading = div()
            .flex()
            .items_center()
            .gap(space::S4)
            .type_step(text::BODY);
        let heading = match &self.changes.result {
            None if self.changes.pending.is_some() || !self.live => {
                heading.child("Reading Git status…")
            }
            None => heading.child("Select a project with a known checkout."),
            Some(Err(error)) => heading.child(*error),
            Some(Ok(report)) => heading
                .child(
                    div()
                        .type_step(text::BODY_STRONG)
                        .child(report.branch.clone()),
                )
                .child(
                    div()
                        .text_color(p.text_secondary)
                        .child(report.checkout.clone()),
                ),
        };
        let body = div().flex().flex_col().gap(space::S4).type_step(text::BODY);
        let body = match &self.changes.result {
            Some(Ok(report)) => body
                .children(
                    report
                        .files
                        .is_empty()
                        .then_some("No uncommitted changes to Hack files."),
                )
                .children(report.files.iter().map(|file| {
                    div()
                        .flex()
                        .gap(space::S5)
                        .items_center()
                        .py(space::S4)
                        .hairline_t(p.border)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .type_step(text::MONO)
                                .font_family(ui.mono.clone())
                                .child(file.path.clone()),
                        )
                        .child(div().text_color(p.text_secondary).child(file.state.clone()))
                })),
            _ => body,
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(space::S4)
            .px(space::S8)
            .pb(space::S5)
            .child(heading.child(button))
            .child(
                div()
                    .id("changed-files")
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
    }

    pub(crate) fn show_changes_fixture(&mut self, name: &str) {
        self.tab = 6;
        // The fixture describes the selected instance's checkout.
        self.changes.root = self.selected_root().map(|(root, _)| root);
        self.changes.result = match name {
            "changes-loading" => None,
            "changes-error" => Some(Err(REFUSED)),
            _ => Some(Ok(Changes {
                branch: "feature/search".into(),
                checkout: "storefront-search".into(),
                files: if name == "changes-clean" {
                    vec![]
                } else {
                    vec![
                        ChangedFile {
                            path: ".hack/hack.config.json".into(),
                            state: "Modified".into(),
                        },
                        ChangedFile {
                            path: ".hack/notes.md".into(),
                            state: "Untracked".into(),
                        },
                    ]
                },
            })),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(files: &[&str]) -> Result<Changes, &'static str> {
        Ok(Changes {
            branch: "main".into(),
            checkout: "storefront".into(),
            files: files
                .iter()
                .map(|path| ChangedFile {
                    path: (*path).into(),
                    state: "Modified".into(),
                })
                .collect(),
        })
    }

    #[test]
    fn the_tab_count_and_not_committed_read_one_status_per_checkout() {
        // One read per checkout: the count on the Config tab and the Not
        // committed entry both call `count_for` on this same value, so
        // there is nothing for them to disagree about.
        let a = PathBuf::from("/work/storefront");
        let b = PathBuf::from("/work/storefront-wt/fix-login");
        let mut pane = ChangesPane {
            root: Some(a.clone()),
            result: Some(status(&[".hack/hack.config.json", ".hack/notes.md"])),
            ..ChangesPane::default()
        };
        assert_eq!(pane.count_for(&a), 2);
        // Config moves to another checkout: its own read, the first kept.
        pane.earlier.insert(a.clone(), pane.result.take().unwrap());
        pane.root = Some(b.clone());
        pane.result = Some(status(&[]));
        assert_eq!(pane.count_for(&b), 0);
        assert_eq!(pane.count_for(&a), 2);
        // A checkout never read counts nothing rather than borrowing another's.
        assert_eq!(pane.count_for(Path::new("/work/other")), 0);
    }
}
