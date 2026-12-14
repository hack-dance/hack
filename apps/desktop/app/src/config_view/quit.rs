//! Quitting or closing the window with unsaved Config drafts: one prompt,
//! "n files have unsaved changes", with Save all, Discard and Cancel. The
//! decisions are `hack_desktop_core::config_edit::quit`; this module reads
//! each file's state, performs the effects and draws the prompt.
//!
//! Save all opens each dirty file in Config and presses the ordinary Save,
//! so every guard Save has still applies. It stops, and the quit is
//! cancelled, at the first file the save didn't leave clean.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement as _, SharedString, Styled as _, Window, div,
    prelude::*, px,
};
use hack_desktop_core::config_edit::quit::{self, Flow, Intent, Next, Readiness};
use hack_desktop_core::viewmodel::InstanceKey;
use hack_desktop_ui::{
    components::{StyledExt as _, Ui, action_button, primary_button},
    icons::Glyph,
    tokens::{space, text},
};

use super::{CliState, ConfigPane, Load, PAIRED_W, Selection, TAB, muted};

/// Where a draft lives, so Save all can show it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DraftOwner {
    /// Machine › Global config.
    Global,
    /// A project's Config: the instance and the checkout it showed.
    Project {
        key: Option<InstanceKey>,
        selection: Selection,
    },
}
use crate::{doctor_view::Pane, view::HackApp};

/// How often Save all looks at the open file.
const STEP: Duration = Duration::from_millis(100);
const PROMPT_W: gpui_kit::Pixels = px(440.);
/// The prompt lists this many files, then "and n more".
const LISTED: usize = 4;
/// Shown only when the dock has no reason of its own (a problem or an
/// outside change already says why); the dock has room for one short line.
pub(super) const STOPPED: &str = "Quit cancelled. This file is still unsaved.";

impl ConfigPane {
    /// Every file with unsaved edits in this pane.
    pub(crate) fn dirty_files(&self) -> impl Iterator<Item = &Path> {
        self.buffers
            .iter()
            .filter(|(_, buffer)| buffer.is_dirty())
            .map(|(path, _)| path.as_path())
    }

    /// Where `file` stands for Save all, while it is the file Config shows.
    fn quit_readiness(&self, file: &Path) -> Readiness {
        if self
            .buffers
            .get(file)
            .is_none_or(|buffer| !buffer.is_dirty())
        {
            return Readiness::Clean;
        }
        // A finished check keeps its task handle; only one that hasn't
        // answered yet (debouncing or running) is pending.
        let checking = matches!(self.cli, CliState::Checking)
            || (self.check_task.is_some() && matches!(self.cli, CliState::Idle));
        let busy = self.load_task.is_some() || self.source_task.is_some() || checking;
        if self.file != file || self.load != Load::Ready {
            return if busy || self.load == Load::Loading {
                Readiness::Waiting
            } else {
                Readiness::Blocked
            };
        }
        if self.can_save() {
            Readiness::Ready
        } else if busy {
            Readiness::Waiting
        } else {
            Readiness::Blocked
        }
    }
}

impl HackApp {
    /// Every dirty draft in both Config panes, in a stable order.
    pub(crate) fn dirty_drafts(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = self
            .config
            .dirty_files()
            .chain(self.parked_config.dirty_files())
            .map(Path::to_path_buf)
            .collect();
        files.sort();
        files.dedup();
        files
    }

    /// Remember which pane, instance and checkout a draft belongs to, so
    /// Save all can show it again.
    pub(super) fn note_draft_owner(&mut self, file: &Path) {
        let owner = if self.config.global {
            DraftOwner::Global
        } else {
            DraftOwner::Project {
                key: self.config.project.clone(),
                selection: self.config.selection.clone(),
            }
        };
        self.draft_owners.insert(file.to_path_buf(), owner);
    }

    /// The window's close button. `true` lets it close.
    pub(crate) fn window_should_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.quit_close_allowed {
            return true;
        }
        self.request_leave(Intent::CloseWindow, window, cx)
    }

    /// macOS asks synchronously. Cancel this request while the ordinary
    /// prompt or a save is active, including a repeated Dock Quit. An idle,
    /// clean window must answer directly instead of calling cx.quit() again.
    #[cfg(target_os = "macos")]
    pub(crate) fn system_quit_allowed(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.quit == Flow::Idle && self.dirty_drafts().is_empty() {
            return true;
        }
        self.request_quit(window, cx);
        false
    }

    /// Cmd-Q.
    pub(crate) fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request_leave(Intent::Quit, window, cx);
    }

    /// `true` when the window may close now; quitting happens here.
    fn request_leave(
        &mut self,
        intent: Intent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let dirty = self.dirty_drafts().len();
        match self.quit.request(intent, dirty) {
            Next::Go(Intent::CloseWindow) => true,
            Next::Go(Intent::Quit) => {
                self.leave(Intent::Quit, window, cx);
                false
            }
            Next::Ask => {
                // Keyboard-modal too: focus leaves the editor for the prompt.
                window.focus(&self.quit_focus, cx);
                cx.notify();
                false
            }
            _ => {
                cx.notify();
                false
            }
        }
    }

    fn leave(&mut self, intent: Intent, window: &mut Window, cx: &mut Context<Self>) {
        self.quit_task = None;
        match intent {
            Intent::Quit => cx.quit(),
            Intent::CloseWindow => {
                self.quit_close_allowed = true;
                window.remove_window();
            }
        }
    }

    fn quit_cancel(&mut self, cx: &mut Context<Self>) {
        self.quit.cancel();
        cx.notify();
    }

    fn quit_discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(intent) = self.quit.discard() {
            // GPUI asks AppKit to quit asynchronously. Discard only the
            // drafts this click approved. Keep the window alive for the
            // terminal and clipboard shutdown handlers. Any new edit gets
            // its own prompt when AppKit asks again.
            #[cfg(target_os = "macos")]
            if intent == Intent::Quit {
                for pane in [&mut self.config, &mut self.parked_config] {
                    for buffer in pane.buffers.values_mut() {
                        buffer.revert();
                    }
                }
            }
            self.leave(intent, window, cx);
        }
        cx.notify();
    }

    fn quit_save_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.quit.save_all(self.dirty_drafts());
        self.follow_quit(next, window, cx);
    }

    /// Stop Save all where it is; nothing more is saved and nothing quits.
    fn quit_stop(&mut self, cx: &mut Context<Self>) {
        self.quit = Flow::Idle;
        self.quit_task = None;
        cx.notify();
    }

    fn follow_quit(&mut self, next: Next, window: &mut Window, cx: &mut Context<Self>) {
        match next {
            Next::Go(intent) => self.leave(intent, window, cx),
            Next::Open(file) => {
                self.show_draft(&file, cx);
                self.schedule_quit_step(window, cx);
            }
            Next::Save => {
                self.save_config(cx);
                self.schedule_quit_step(window, cx);
            }
            Next::Wait => self.schedule_quit_step(window, cx),
            Next::Stopped(file) => {
                self.quit_task = None;
                self.show_draft(&file, cx);
                let explained = self.config.blocks_save()
                    || self.config.buffer().is_some_and(|b| b.outside().is_some());
                if self.config.file == file && self.config.error.is_none() && !explained {
                    self.config.error = Some(STOPPED.into());
                }
            }
            Next::Ask | Next::Stay => {}
        }
        cx.notify();
    }

    fn schedule_quit_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quit_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(STEP).await;
            let _ = this.update_in(cx, |app, window, cx| app.quit_step(window, cx));
        }));
    }

    fn quit_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.quit.current().map(Path::to_path_buf) else {
            return;
        };
        let readiness = if self.dirty_drafts().contains(&file) {
            self.config.quit_readiness(&file)
        } else {
            Readiness::Clean
        };
        let remaining = self.dirty_drafts();
        let next = self.quit.step(readiness, &remaining);
        self.follow_quit(next, window, cx);
    }

    /// Show `file` in Config: the global pane, or its project's instance on
    /// the Config tab. Its draft is kept by path, so it opens as it was.
    fn show_draft(&mut self, file: &Path, cx: &mut Context<Self>) {
        match self.draft_owners.get(file).cloned() {
            Some(DraftOwner::Global) => {
                self.pane = Pane::Configuration;
                self.settle_config_pane(cx);
                // The draft may be another CLI's global file (the selected
                // CLI changed since): show that draft, not a fresh read of
                // the current CLI's file.
                if self.config.global
                    && self.config.file != file
                    && self.config.buffers.contains_key(file)
                {
                    self.config.load_task = None;
                    self.config.file = file.to_path_buf();
                    self.config.load = Load::Ready;
                    self.config.editor = None;
                    self.config.refresh_issues();
                }
            }
            Some(DraftOwner::Project { key, selection }) => {
                if self.pane != Pane::Project {
                    self.pane = Pane::Project;
                    self.settle_config_pane(cx);
                }
                if let Some(key) = key
                    && self.model.selected_key().as_ref() != Some(&key)
                {
                    self.select_instance(key, cx);
                }
                self.set_tab(TAB, cx);
                self.sync_config_tab(cx);
                // An instance can show several checkouts (Viewing as): open
                // the one this draft belongs to.
                if self.config.selection.root != selection.root {
                    self.select_config_target(selection, cx);
                } else if self.config.viewing.is_some() || self.config.file != file {
                    // A file opened read-only from Files is on screen: go
                    // back to the config the draft belongs to.
                    self.config.viewing = None;
                    self.config.viewing_reads = None;
                    self.config.editor = None;
                    self.open_config(cx);
                }
            }
            // Not known: Save all can't show it, so it stops there.
            None => {}
        }
    }

    /// The prompt, over everything, while it is open or Save all runs.
    pub(crate) fn quit_prompt(&self, ui: &Ui, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (files, saving) = match &self.quit {
            Flow::Idle => return None,
            Flow::Asking { files, .. } => (*files, None),
            Flow::Saving { current, .. } => (self.dirty_drafts().len().max(1), Some(current)),
        };
        let dirty = self.dirty_drafts();
        let mut list = div().flex().flex_col().gap(space::S2);
        for file in dirty.iter().take(LISTED) {
            list = list.child(
                div()
                    .flex()
                    .gap(space::S3)
                    .items_baseline()
                    .child(
                        div()
                            .type_step(text::SMALL_STRONG)
                            .text_color(ui.p.text_primary)
                            .child(self.draft_label(file)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(ui.mono.clone())
                            .type_step(text::MONO)
                            .text_color(ui.p.text_muted)
                            .child(file_name(file)),
                    ),
            );
        }
        if dirty.len() > LISTED {
            list = list.child(muted(format!("and {} more", dirty.len() - LISTED), ui));
        }
        let note = match saving {
            Some(file) => format!("Saving {} in Config…", file_name(file)),
            None => "Save all saves each file with the usual checks and stops at any that needs you. Discard leaves without saving.".into(),
        };
        let busy = saving.is_some();
        let button = |id: &'static str, glyph: Glyph, label: &'static str, enabled: bool| {
            action_button(id, glyph, label, enabled, ui)
                .w(PAIRED_W)
                .justify_center()
        };
        let foot = div()
            .flex()
            .justify_end()
            .gap(space::S4)
            .child(
                button("quit-cancel", Glyph::Close, "Cancel", true).on_click(cx.listener(
                    move |app, _, _, cx| {
                        if busy {
                            app.quit_stop(cx);
                        } else {
                            app.quit_cancel(cx);
                        }
                    },
                )),
            )
            .child(
                button("quit-discard", Glyph::Minus, "Discard", !busy).when(!busy, |d| {
                    d.on_click(cx.listener(|app, _, window, cx| app.quit_discard(window, cx)))
                }),
            )
            .child(if busy {
                button("quit-save-all", Glyph::Check, "Save all", false)
            } else {
                primary_button("quit-save-all", Glyph::Check, "Save all", ui)
                    .w(PAIRED_W)
                    .justify_center()
                    .on_click(cx.listener(|app, _, window, cx| app.quit_save_all(window, cx)))
            });
        let card = div()
            .id("quit-prompt")
            .track_focus(&self.quit_focus)
            .key_context("QuitPrompt")
            // Escape is Cancel; no other key reaches the app behind it.
            .on_key_down(
                cx.listener(move |app, event: &gpui_kit::KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        if busy {
                            app.quit_stop(cx);
                        } else {
                            app.quit_cancel(cx);
                        }
                    }
                    cx.stop_propagation();
                }),
            )
            .w(PROMPT_W)
            .p(space::S7)
            .rounded(px(8.))
            .bg(ui.p.surface)
            .hairline(ui.p.border)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(space::S6)
            .child(
                div()
                    .type_step(text::HEADLINE)
                    .text_color(ui.p.text_primary)
                    .child(quit::title(files)),
            )
            .child(list)
            .child(muted(note, ui))
            .child(foot);
        Some(
            gpui_kit::deferred(
                div()
                    .id("quit-scrim")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .flex()
                    .justify_center()
                    .items_start()
                    .pt(px(96.))
                    .bg(gpui_kit::hsla(0., 0., 0., 0.24))
                    .child(card),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// "Global config", or the project (and branch) the draft belongs to.
    fn draft_label(&self, file: &Path) -> SharedString {
        match self.draft_owners.get(file) {
            Some(DraftOwner::Global) => "Global config".into(),
            Some(DraftOwner::Project { key: Some(key), .. }) => instance_label(key).into(),
            _ => "Config".into(),
        }
    }
}

fn instance_label(key: &InstanceKey) -> String {
    match &key.branch {
        Some(branch) => format!("{} · {branch}", key.project),
        None => key.project.clone(),
    }
}

fn file_name(file: &Path) -> String {
    file.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use hack_desktop_core::config_edit::{Buffer, Format, JsonPath, Op};
    use serde_json::json;

    use super::*;

    const LEGACY: &str = "{\n  \"name\": \"acme-web\"\n}\n";
    const NATIVE: &str = "{\n  \"schema_version\": 1,\n  \"name\": \"acme-web\"\n}\n";

    fn path() -> PathBuf {
        PathBuf::from("/work/acme-web/.hack/hack.config.json")
    }

    fn pane(text: &str) -> ConfigPane {
        let path = path();
        let mut pane = ConfigPane {
            file: path.clone(),
            load: Load::Ready,
            ..ConfigPane::default()
        };
        pane.buffers
            .insert(path.clone(), Buffer::from_text(&path, Format::Json, text));
        pane.refresh_issues();
        pane
    }

    fn edit(pane: &mut ConfigPane, value: serde_json::Value) {
        pane.buffer_mut()
            .unwrap()
            .edit(Op::Set {
                path: JsonPath::parse("/lifecycle/up/before"),
                value,
            })
            .unwrap();
        pane.refresh_issues();
    }

    #[test]
    fn a_clean_draft_needs_no_save() {
        let pane = pane(LEGACY);
        assert_eq!(pane.dirty_files().count(), 0);
        assert_eq!(pane.quit_readiness(&path()), Readiness::Clean);
    }

    #[test]
    fn a_valid_legacy_draft_is_ready_and_an_invalid_one_blocks() {
        let mut pane = pane(LEGACY);
        edit(
            &mut pane,
            json!([{ "name": "migrate", "run": "bun run db:migrate" }]),
        );
        assert_eq!(pane.dirty_files().collect::<Vec<_>>(), [path().as_path()]);
        assert_eq!(pane.quit_readiness(&path()), Readiness::Ready);
        edit(&mut pane, json!([{ "name": "migrate", "run": "" }]));
        assert_eq!(pane.quit_readiness(&path()), Readiness::Blocked);
    }

    /// A native draft is saved only after the CLI answered for its text:
    /// while that runs Save all waits, and without an answer it can't save.
    #[test]
    fn a_native_draft_waits_for_its_cli_check() {
        let mut pane = pane(NATIVE);
        pane.buffer_mut()
            .unwrap()
            .set_text(&NATIVE.replace("acme-web", "acme"));
        pane.refresh_issues();
        assert_eq!(pane.quit_readiness(&path()), Readiness::Blocked);
        pane.cli = CliState::Checking;
        assert_eq!(pane.quit_readiness(&path()), Readiness::Waiting);
        pane.cli = CliState::Checked {
            at: std::time::SystemTime::now(),
            result: hack_desktop_core::config_edit::validate::CliCheck::Valid,
        };
        assert_eq!(pane.quit_readiness(&path()), Readiness::Ready);
    }

    /// A check that answered with problems keeps its task handle; Save all
    /// stops at once instead of waiting it out.
    #[test]
    fn a_finished_check_with_problems_blocks_at_once() {
        let mut pane = pane(NATIVE);
        pane.buffer_mut()
            .unwrap()
            .set_text(&NATIVE.replace("acme-web", "acme"));
        pane.refresh_issues();
        pane.check_task = Some(gpui_kit::Task::ready(()));
        assert_eq!(
            pane.quit_readiness(&path()),
            Readiness::Waiting,
            "not answered yet"
        );
        pane.cli = CliState::Checked {
            at: std::time::SystemTime::now(),
            result: hack_desktop_core::config_edit::validate::CliCheck::Problems(Vec::new()),
        };
        assert_ne!(pane.quit_readiness(&path()), Readiness::Waiting);
    }

    #[test]
    fn a_draft_not_shown_yet_waits_while_config_loads() {
        let mut pane = pane(LEGACY);
        edit(
            &mut pane,
            json!([{ "name": "migrate", "run": "bun run db:migrate" }]),
        );
        pane.file = PathBuf::from("/work/other/.hack/hack.config.json");
        pane.load = Load::Loading;
        assert_eq!(pane.quit_readiness(&path()), Readiness::Waiting);
        pane.load = Load::Missing;
        assert_eq!(pane.quit_readiness(&path()), Readiness::Blocked);
    }

    /// Need gpui's test-support: run with `--features screenshots`.
    #[cfg(feature = "screenshots")]
    mod window {
        use std::sync::Arc;

        use gpui_kit::{AnyWindowHandle, Entity, HeadlessAppContext, WindowOptions};
        use hack_desktop_core::fixtures::{self, Fixture};
        use hack_desktop_core::source::FixtureSource;

        use super::*;
        use crate::config_view::{Selection, config_path};

        /// A private folder with a legacy `.hack/hack.config.json`.
        fn checkout() -> PathBuf {
            let root = std::env::temp_dir().join(format!(
                "quit-prompt-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(root.join(".hack")).unwrap();
            std::fs::write(config_path(&root), LEGACY).unwrap();
            root
        }

        /// A window whose project Config holds a dirty, valid draft of
        /// `root`'s file. `live` lets Save write.
        fn open(root: &Path, live: bool) -> (HeadlessAppContext, AnyWindowHandle, Entity<HackApp>) {
            let mut cx = HeadlessAppContext::with_platform(
                Arc::new(gpui_kit::NoopTextSystem::new()),
                Arc::new(hack_desktop_ui::icons::Assets),
                || Ok(None),
            );
            cx.update(gpui_kit::init);
            let options = WindowOptions {
                focus: false,
                show: false,
                ..WindowOptions::default()
            };
            let root = root.to_path_buf();
            let (handle, app) = cx
                .update(|cx| {
                    gpui_kit::open_window(options, cx, |window, cx| {
                        cx.new(|cx| {
                            let fixture = Fixture::Running;
                            let mut a =
                                HackApp::new(Arc::new(FixtureSource(fixture)), false, window, cx);
                            a.select(fixtures::selected(fixture));
                            a.watch_window(window, cx);
                            a.tab = TAB;
                            a.config.project = a.model.selected_key();
                            a.config.selection = Selection {
                                root: root.clone(),
                                ..Selection::default()
                            };
                            let file = config_path(&root);
                            let mut buffer = Buffer::open(&file, Format::Json).unwrap();
                            buffer
                                .edit(Op::Set {
                                    path: JsonPath::parse("/lifecycle/up/before"),
                                    value: json!([{ "name": "migrate", "run": "bun run db:migrate" }]),
                                })
                                .unwrap();
                            a.config.file = file.clone();
                            a.config.buffers.insert(file.clone(), buffer);
                            a.config.load = Load::Ready;
                            a.config.refresh_issues();
                            a.note_draft_owner(&file);
                            a.live = live;
                            a
                        })
                    })
                })
                .expect("open a headless window");
            (cx, handle, app)
        }

        fn close(
            cx: &mut HeadlessAppContext,
            handle: AnyWindowHandle,
            app: &Entity<HackApp>,
        ) -> bool {
            cx.update_window(handle, |_, window, cx| {
                app.update(cx, |app, cx| app.window_should_close(window, cx))
            })
            .unwrap()
        }

        fn is_open(cx: &mut HeadlessAppContext, handle: AnyWindowHandle) -> bool {
            cx.update_window(handle, |_, _, _| ()).is_ok()
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn system_quit_rechecks_drafts_and_does_not_replace_a_pending_prompt() {
            let root = checkout();
            let (mut cx, handle, app) = open(&root, false);
            let request = |cx: &mut HeadlessAppContext| {
                cx.update_window(handle, |_, window, cx| {
                    app.update(cx, |app, cx| app.system_quit_allowed(window, cx))
                })
                .unwrap()
            };
            assert!(!request(&mut cx));
            assert!(!request(&mut cx));
            cx.update(|cx| {
                assert_eq!(
                    app.read(cx).quit,
                    Flow::Asking {
                        intent: Intent::Quit,
                        files: 1
                    }
                );
                app.update(cx, |app, cx| app.quit_cancel(cx));
                assert_eq!(app.read(cx).dirty_drafts(), [config_path(&root)]);
            });
            assert!(!close(&mut cx, handle, &app));
            assert!(!request(&mut cx));
            cx.update(|cx| {
                assert_eq!(
                    app.read(cx).quit,
                    Flow::Asking {
                        intent: Intent::CloseWindow,
                        files: 1
                    }
                );
                app.update(cx, |app, cx| {
                    app.quit_cancel(cx);
                    app.config.buffers.clear();
                });
            });
            assert!(request(&mut cx));
            assert!(is_open(&mut cx, handle));
            assert_eq!(std::fs::read_to_string(config_path(&root)).unwrap(), LEGACY);
            std::fs::remove_dir_all(root).unwrap();
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn system_quit_leaves_an_active_save_in_charge() {
            let root = checkout();
            let (mut cx, handle, app) = open(&root, false);
            cx.update_window(handle, |_, window, cx| {
                app.update(cx, |app, cx| {
                    assert!(!app.system_quit_allowed(window, cx));
                    app.quit_save_all(window, cx);
                    assert!(!app.system_quit_allowed(window, cx));
                    assert_eq!(app.quit.current(), Some(config_path(&root).as_path()));
                    assert!(matches!(
                        app.quit,
                        Flow::Saving {
                            intent: Intent::Quit,
                            attempted: false,
                            waits: 0,
                            ..
                        }
                    ));
                    assert!(app.quit_task.is_some());
                });
            })
            .unwrap();
            assert!(is_open(&mut cx, handle));
            assert_eq!(std::fs::read_to_string(config_path(&root)).unwrap(), LEGACY);
            std::fs::remove_dir_all(root).unwrap();
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn discard_keeps_quit_handlers_alive_and_does_not_approve_later_edits() {
            let root = checkout();
            let (mut cx, handle, app) = open(&root, false);
            cx.update_window(handle, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let earlier = root.join("other/hack.config.json");
                    let mut draft = Buffer::from_text(&earlier, Format::Json, "{}\n");
                    draft.set_text("{ \"sessions\": {} }\n");
                    app.parked_config.buffers.insert(earlier, draft);
                    assert_eq!(app.dirty_drafts().len(), 2);
                    assert!(!app.system_quit_allowed(window, cx));
                    app.quit_discard(window, cx);
                    assert!(app.dirty_drafts().is_empty());
                    assert!(app.system_quit_allowed(window, cx));
                    assert!(!app.quit_close_allowed);
                });
            })
            .unwrap();
            assert!(is_open(&mut cx, handle));
            cx.update_window(handle, |_, window, cx| {
                app.update(cx, |app, cx| {
                    app.config.buffer_mut().unwrap().set_text("{}\n");
                    assert!(!app.system_quit_allowed(window, cx));
                    assert_eq!(app.dirty_drafts(), [config_path(&root)]);
                });
            })
            .unwrap();
            assert_eq!(std::fs::read_to_string(config_path(&root)).unwrap(), LEGACY);
            std::fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn closing_with_a_dirty_draft_asks_and_cancel_keeps_it() {
            let root = checkout();
            let (mut cx, handle, app) = open(&root, false);
            assert!(!close(&mut cx, handle, &app));
            cx.update(|cx| {
                assert_eq!(
                    app.read(cx).quit,
                    Flow::Asking {
                        intent: Intent::CloseWindow,
                        files: 1
                    }
                );
            });
            cx.update(|cx| app.update(cx, |app, cx| app.quit_cancel(cx)));
            cx.update(|cx| {
                assert_eq!(app.read(cx).quit, Flow::Idle);
                assert_eq!(app.read(cx).dirty_drafts(), [config_path(&root)]);
            });
            assert!(is_open(&mut cx, handle));
            std::fs::remove_dir_all(root).unwrap();
        }

        /// Two checkouts of one instance (Viewing as): Save all opens the
        /// checkout the draft came from, not the one on screen.
        #[test]
        fn save_all_opens_the_drafts_own_checkout() {
            let root = checkout();
            let other = checkout();
            let (mut cx, _handle, app) = open(&root, false);
            cx.update(|cx| {
                app.update(cx, |app, cx| {
                    app.config.selection = Selection {
                        root: other.clone(),
                        ..Selection::default()
                    };
                    app.show_draft(&config_path(&root), cx);
                    assert_eq!(app.config.selection.root, root);
                });
            });
            std::fs::remove_dir_all(root).unwrap();
            std::fs::remove_dir_all(other).unwrap();
        }

        /// A Compose file opened read-only from Files is on screen: Save all
        /// goes back to the draft's config instead of stopping.
        #[test]
        fn save_all_leaves_a_viewed_file_for_the_draft() {
            let root = checkout();
            let (mut cx, _handle, app) = open(&root, false);
            cx.update(|cx| {
                app.update(cx, |app, cx| {
                    let compose = root.join(".hack/docker-compose.yml");
                    app.config.viewing = Some(compose.clone());
                    app.config.file = compose;
                    app.show_draft(&config_path(&root), cx);
                    assert!(app.config.viewing.is_none());
                });
            });
            std::fs::remove_dir_all(root).unwrap();
        }

        /// A global draft from a CLI that is no longer selected: Save all
        /// shows that draft rather than the current CLI's global file.
        #[test]
        fn save_all_reopens_an_earlier_clis_global_draft() {
            let root = checkout();
            let (mut cx, _handle, app) = open(&root, false);
            cx.update(|cx| {
                app.update(cx, |app, cx| {
                    let earlier = root.join("earlier-home/hack.config.json");
                    let mut draft = Buffer::from_text(&earlier, Format::Json, "{}\n");
                    draft.set_text("{ \"sessions\": { \"mux\": \"none\" } }\n");
                    app.pane = Pane::Configuration;
                    app.settle_config_pane(cx);
                    app.config.buffers.insert(earlier.clone(), draft);
                    app.draft_owners.insert(earlier.clone(), DraftOwner::Global);
                    app.config.file = root.join("current-home/hack.config.json");
                    app.show_draft(&earlier, cx);
                    assert!(app.config.global);
                    assert_eq!(app.config.file, earlier);
                    assert!(app.config.load == Load::Ready);
                });
            });
            std::fs::remove_dir_all(root).unwrap();
        }

        /// The prompt takes keyboard focus, so typing can't reach the draft.
        #[test]
        fn the_prompt_takes_keyboard_focus() {
            let root = checkout();
            let (mut cx, handle, app) = open(&root, false);
            assert!(!close(&mut cx, handle, &app));
            let focused = cx
                .update_window(handle, |_, window, cx| {
                    use gpui_kit::test::TestWindowExt as _;
                    window.render_frame(cx);
                    app.read(cx).quit_focus.is_focused(window)
                })
                .unwrap();
            assert!(focused);
            std::fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn discard_closes_the_window_without_writing() {
            let root = checkout();
            let (mut cx, handle, app) = open(&root, true);
            assert!(!close(&mut cx, handle, &app));
            cx.update_window(handle, |_, window, cx| {
                app.update(cx, |app, cx| app.quit_discard(window, cx));
            })
            .unwrap();
            cx.run_until_parked();
            assert!(!is_open(&mut cx, handle));
            assert_eq!(std::fs::read_to_string(config_path(&root)).unwrap(), LEGACY);
            std::fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn save_all_writes_the_draft_then_closes() {
            let root = checkout();
            let (mut cx, handle, app) = open(&root, true);
            assert!(!close(&mut cx, handle, &app));
            cx.update_window(handle, |_, window, cx| {
                app.update(cx, |app, cx| app.quit_save_all(window, cx));
            })
            .unwrap();
            for _ in 0..20 {
                if !is_open(&mut cx, handle) {
                    break;
                }
                cx.advance_clock(STEP);
                cx.run_until_parked();
            }
            assert!(!is_open(&mut cx, handle));
            let saved = std::fs::read_to_string(config_path(&root)).unwrap();
            assert!(saved.contains("bun run db:migrate"), "{saved}");
            std::fs::remove_dir_all(root).unwrap();
        }

        /// The save never lands (here: the app isn't live, so Save does
        /// nothing): the quit is cancelled, the draft stays, and Config says
        /// why.
        #[test]
        fn a_save_that_does_not_land_cancels_the_close() {
            let root = checkout();
            let (mut cx, handle, app) = open(&root, false);
            assert!(!close(&mut cx, handle, &app));
            cx.update_window(handle, |_, window, cx| {
                app.update(cx, |app, cx| app.quit_save_all(window, cx));
            })
            .unwrap();
            for _ in 0..20 {
                cx.advance_clock(STEP);
                cx.run_until_parked();
            }
            assert!(is_open(&mut cx, handle));
            cx.update(|cx| {
                let app = app.read(cx);
                assert_eq!(app.quit, Flow::Idle);
                assert_eq!(app.dirty_drafts(), [config_path(&root)]);
                assert_eq!(app.config.error.as_deref(), Some(STOPPED));
            });
            assert_eq!(std::fs::read_to_string(config_path(&root)).unwrap(), LEGACY);
            std::fs::remove_dir_all(root).unwrap();
        }

        /// Env › Declared by can create the first dirty draft of a project's
        /// config before the Config tab was ever opened: the quit prompt must
        /// still name the project and Save all must open Config and save it.
        #[test]
        fn save_all_saves_a_draft_patched_from_env_before_config_opened() {
            let root = checkout();
            let file = config_path(&root);
            let mut cx = HeadlessAppContext::with_platform(
                Arc::new(gpui_kit::NoopTextSystem::new()),
                Arc::new(hack_desktop_ui::icons::Assets),
                || Ok(None),
            );
            cx.update(gpui_kit::init);
            let options = WindowOptions {
                focus: false,
                show: false,
                ..WindowOptions::default()
            };
            let root_for_init = root.clone();
            let (handle, app) = cx
                .update(|cx| {
                    gpui_kit::open_window(options, cx, |window, cx| {
                        cx.new(|cx| {
                            let fixture = Fixture::Running;
                            let mut a =
                                HackApp::new(Arc::new(FixtureSource(fixture)), false, window, cx);
                            a.select("storefront");
                            let mut snapshot = a.model.snapshot().unwrap().clone();
                            snapshot
                                .projects
                                .projects
                                .iter_mut()
                                .find(|p| p.name == "storefront")
                                .unwrap()
                                .repo_root = Some(root_for_init.to_string_lossy().into_owned());
                            let token = a.model.begin_refresh();
                            assert!(a.apply_refresh(token, Ok(snapshot), cx));
                            a.watch_window(window, cx);
                            a.tab = 2; // Env tab; Config tab has never been opened.
                            a.live = true;
                            a
                        })
                    })
                })
                .expect("open a headless window");

            cx.update(|cx| {
                app.update(cx, |a, cx| {
                    a.patch_config_draft(
                        &file,
                        |_| {
                            Ok(vec![Op::Set {
                                path: JsonPath::parse("/lifecycle/up/before"),
                                value: json!([{ "name": "migrate", "run": "bun run db:migrate" }]),
                            }])
                        },
                        cx,
                    )
                    .expect("patch draft");
                    assert_eq!(a.draft_label(&file).as_ref(), "storefront");
                    assert_eq!(a.dirty_drafts(), std::slice::from_ref(&file));
                });
            });

            assert!(!close(&mut cx, handle, &app));
            cx.update_window(handle, |_, window, cx| {
                app.update(cx, |app, cx| app.quit_save_all(window, cx));
            })
            .unwrap();
            for _ in 0..20 {
                if !is_open(&mut cx, handle) {
                    break;
                }
                cx.advance_clock(STEP);
                cx.run_until_parked();
            }
            assert!(!is_open(&mut cx, handle));
            let saved = std::fs::read_to_string(&file).unwrap();
            assert!(saved.contains("bun run db:migrate"), "{saved}");
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}
