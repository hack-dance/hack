//! The Files side panel (Cmd-B): 264 px on the right of the project view,
//! beside the tab body and the log drawer, open across tabs.
//!
//! Its root is the selected instance's checkout by default, or one service,
//! whose container and volume files show read-only as before. In the
//! checkout, Hack's own files open in Config, generated output is
//! read-only, and any other file opens in the user's editor.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use gpui_kit::base::{Popover, TestSupportExt as _};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::{AnyElement, Context, Div, Entity, IntoElement, Window, div, prelude::*, px};
use hack_desktop_core::checkout_tree::{self, Role, TreeEntry};
use hack_desktop_core::viewmodel::{DetailView, InstanceKey};
use hack_desktop_ui::components::{StyledExt as _, Ui, icon, icon_button};
use hack_desktop_ui::icons::Glyph;
use hack_desktop_ui::tokens::{radius, size, space, text};

use crate::view::HackApp;

/// The panel's width; it pushes the tab body, it does not cover it.
pub(crate) const WIDTH: f32 = 264.;
const ROW: f32 = 28.;
const INDENT: f32 = 16.;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PanelRoot {
    Checkout,
    Service(String),
}

#[derive(Default)]
pub(crate) struct FilesPanel {
    /// The instance this state belongs to; another instance starts fresh.
    key: Option<InstanceKey>,
    root: Option<PanelRoot>,
    expanded: BTreeSet<String>,
    children: HashMap<String, Result<Vec<TreeEntry>, String>>,
    /// Directories being read in the background (a slow or network disk
    /// must not freeze the window).
    reading: BTreeSet<String>,
    /// Bumped when the cache is dropped, so a late read is discarded.
    generation: u64,
    /// The checkout the cached listings were read from. The same instance
    /// can move (another CLI install registers it elsewhere); a new root
    /// drops the cache.
    read_root: Option<PathBuf>,
    selected: Option<String>,
    /// Why the last file did not open in the editor.
    notice: Option<String>,
    pub(crate) filter: String,
    /// Fixtures only: an example checkout on disk in place of the fixture's
    /// (nonexistent) root.
    pub(crate) fixture_root: Option<PathBuf>,
}

impl FilesPanel {
    /// `.hack` starts expanded.
    fn fresh(key: InstanceKey) -> Self {
        Self {
            key: Some(key),
            root: Some(PanelRoot::Checkout),
            expanded: BTreeSet::from([".hack".to_owned()]),
            ..Self::default()
        }
    }
}

pub(crate) fn new_filter(window: &mut Window, cx: &mut Context<HackApp>) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx).placeholder("Filter files"))
}

impl HackApp {
    fn panel_for(&mut self, key: &InstanceKey) {
        if self.files_panel.key.as_ref() != Some(key) {
            let filter = std::mem::take(&mut self.files_panel.filter);
            let fixture_root = self.files_panel.fixture_root.take();
            // Never reset: a read from an earlier visit to the same instance
            // must not match the fresh panel.
            let generation = self.files_panel.generation + 1;
            self.files_panel = FilesPanel::fresh(key.clone());
            self.files_panel.filter = filter;
            self.files_panel.fixture_root = fixture_root;
            self.files_panel.generation = generation;
        }
    }

    /// The service Files pane is shared by the panel (narrow, stacked) and
    /// the service's Files tab (full width); each sets its own layout.
    pub(crate) fn set_files_pane_stacked(&mut self, stacked: bool, cx: &mut Context<Self>) {
        if let Some((_, _, pane)) = &self.files.pane {
            pane.update(cx, |pane, cx| {
                if pane.stacked != stacked {
                    pane.stacked = stacked;
                    cx.notify();
                }
            });
        }
    }

    /// Drop every cached listing so the tree reads the disk again.
    pub(crate) fn reread_files_tree(&mut self) {
        self.files_panel.children.clear();
        self.files_panel.reading.clear();
        self.files_panel.generation += 1;
    }

    /// Fixtures: read the example checkout now, so a single rendered frame
    /// shows the tree.
    fn prime_files_tree(&mut self, root: &std::path::Path) {
        let mut pending = vec![String::new()];
        pending.extend(self.files_panel.expanded.iter().cloned());
        for rel in pending {
            let listing = checkout_tree::list(root, &rel);
            self.files_panel.children.insert(rel, listing);
        }
        self.files_panel.read_root = Some(root.to_path_buf());
    }

    fn checkout_root(&self, d: &DetailView) -> Option<PathBuf> {
        if let Some(root) = &self.files_panel.fixture_root {
            return Some(root.clone());
        }
        self.model
            .instance_checkout(&d.key)
            .map(|(root, _)| PathBuf::from(root))
    }

    /// A directory's cached listing, or `None` while it is read in the
    /// background; the panel redraws when the read lands.
    fn tree_children(
        &mut self,
        root: &std::path::Path,
        rel: &str,
        cx: &mut Context<Self>,
    ) -> Option<&Result<Vec<TreeEntry>, String>> {
        if self.files_panel.read_root.as_deref() != Some(root) {
            self.reread_files_tree();
            self.files_panel.read_root = Some(root.to_path_buf());
        }
        if !self.files_panel.children.contains_key(rel)
            && self.files_panel.reading.insert(rel.to_owned())
        {
            let key = self.files_panel.key.clone();
            let generation = self.files_panel.generation;
            let root = root.to_path_buf();
            let rel = rel.to_owned();
            cx.spawn(async move |this, cx| {
                let dir = rel.clone();
                let listing = cx
                    .background_executor()
                    .spawn(async move { checkout_tree::list(&root, &dir) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    let panel = &mut this.files_panel;
                    if panel.key == key && panel.generation == generation {
                        panel.reading.remove(&rel);
                        panel.children.insert(rel, listing);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.files_panel.children.get(rel)
    }

    /// Visible rows, depth first, for the expanded directories that have
    /// been read.
    fn tree_rows(
        &mut self,
        root: &std::path::Path,
        cx: &mut Context<Self>,
    ) -> Vec<(usize, TreeEntry)> {
        let mut rows = Vec::new();
        let mut stack: Vec<(usize, TreeEntry)> = match self.tree_children(root, "", cx) {
            Some(Ok(entries)) => entries.iter().rev().cloned().map(|e| (0, e)).collect(),
            _ => Vec::new(),
        };
        while let Some((depth, entry)) = stack.pop() {
            if entry.dir
                && self.files_panel.expanded.contains(&entry.path)
                && let Some(Ok(children)) = self.tree_children(root, &entry.path, cx)
            {
                stack.extend(children.iter().rev().cloned().map(|e| (depth + 1, e)));
            }
            rows.push((depth, entry));
        }
        rows
    }

    fn open_tree_entry(&mut self, root: PathBuf, entry: TreeEntry, cx: &mut Context<Self>) {
        self.files_panel.selected = Some(entry.path.clone());
        self.files_panel.notice = None;
        if entry.dir {
            if !self.files_panel.expanded.remove(&entry.path) {
                // Opening a folder reads it again: files change outside.
                self.files_panel.children.remove(&entry.path);
                self.files_panel.expanded.insert(entry.path.clone());
            }
        } else {
            match checkout_tree::role(&entry.path) {
                // Hack's own files open in Config › Source: the clicked
                // file, not whichever config Config would pick.
                Role::Hack => {
                    if !self.open_hack_file(&root, &entry.path, cx) {
                        self.open_in_editor(root, entry.path, cx);
                    }
                }
                Role::Generated => {}
                Role::Other => self.open_in_editor(root, entry.path, cx),
            }
        }
        cx.notify();
    }

    /// Launch the editor off the UI thread (a launcher can be slow or hang)
    /// and say on the panel when it fails, while that file is still selected.
    fn open_in_editor(&mut self, root: PathBuf, rel: String, cx: &mut Context<Self>) {
        let key = self.files_panel.key.clone();
        cx.spawn(async move |this, cx| {
            let target = rel.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let path = checkout_tree::absolute(&root, &target)
                        .ok_or("This file is outside the checkout or behind a link.")?;
                    crate::files_view::open_text_file(&path)
                })
                .await;
            if let Err(why) = result {
                let _ = this.update(cx, |this, cx| {
                    if this.files_panel.key == key
                        && this.files_panel.selected.as_deref() == Some(rel.as_str())
                    {
                        this.files_panel.notice = Some(why.to_owned());
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// The panel itself.
    pub(crate) fn files_side_panel(
        &mut self,
        d: &DetailView,
        ui: &Ui,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.panel_for(&d.key);
        let p = ui.p;
        let root = self.files_panel.root.clone().unwrap_or(PanelRoot::Checkout);
        let instance = d.branch.clone().unwrap_or_else(|| "main".into());
        let body: AnyElement = match &root {
            PanelRoot::Checkout => self.checkout_tree_view(d, ui, cx).into_any_element(),
            PanelRoot::Service(service) => {
                self.files.service = Some((d.key.clone(), service.clone()));
                let view = self.project_files(d, ui, window, cx);
                self.set_files_pane_stacked(true, cx);
                view.px(space::S6).into_any_element()
            }
        };
        div()
            .id("files-panel")
            .w(px(WIDTH))
            .flex_none()
            .min_h_0()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(p.border)
            .child(
                div()
                    .h(px(36.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .px(space::S6)
                    .type_step(text::BODY_STRONG)
                    .text_color(p.text_primary)
                    .child(div().flex_1().child("Files"))
                    .child(
                        icon_button("files-reread", Glyph::Restart, ui)
                            .tooltip(|window, cx| Tooltip::new("Read again").build(window, cx))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reread_files_tree();
                                cx.notify();
                            })),
                    )
                    .child(
                        icon_button("files-collapse", Glyph::ChevronUp, ui)
                            .tooltip(|window, cx| Tooltip::new("Collapse all").build(window, cx))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.files_panel.expanded.clear();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .px(space::S6)
                    .pb(space::S4)
                    .flex()
                    .flex_col()
                    .gap(space::S4)
                    .child(self.files_root_picker(d, &root, &instance, ui, cx))
                    .children(matches!(root, PanelRoot::Checkout).then(|| {
                        div()
                            .h(px(28.))
                            .flex()
                            .items_center()
                            .rounded(radius::CONTROL)
                            .bg(p.surface)
                            .hairline(p.border_strong)
                            .child(
                                Input::new(&self.files_filter)
                                    .appearance(false)
                                    .small()
                                    .cleanable(true)
                                    .prefix(icon(Glyph::Search, size::ICON, p.text_muted)),
                            )
                    })),
            )
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
            .child(
                div()
                    .flex_none()
                    .px(space::S6)
                    .py(space::S4)
                    .type_step(text::SMALL)
                    .text_color(p.text_muted)
                    .child(
                        "In Checkout, Hack files open in Config and other files in your \
                         editor. Services show their container and volume files, read-only.",
                    ),
            )
            .into_any_element()
    }

    fn files_root_picker(
        &self,
        d: &DetailView,
        root: &PanelRoot,
        instance: &str,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui.p;
        let label = match root {
            PanelRoot::Checkout => format!("Checkout · {instance}"),
            PanelRoot::Service(service) => format!("Service · {service}"),
        };
        let trigger = div()
            .id("files-root")
            .h(px(28.))
            .flex()
            .items_center()
            .gap(space::S2)
            .px(space::S4)
            .rounded(radius::CONTROL)
            .hairline(p.border_strong)
            .cursor_pointer()
            .type_step(text::BODY)
            .text_color(p.text_primary)
            .child(icon(
                if matches!(root, PanelRoot::Checkout) {
                    Glyph::Branch
                } else {
                    Glyph::Container
                },
                size::ICON,
                p.text_secondary,
            ))
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(icon(Glyph::ChevronDown, px(12.), p.text_secondary))
            .test_support()
            .into_any_element();
        // Service roots read the container through Compose.
        let services: Vec<String> = if d.backend == "native" {
            Vec::new()
        } else {
            d.services.iter().map(|s| s.name.clone()).collect()
        };
        let choices: Vec<(PanelRoot, String)> =
            std::iter::once((PanelRoot::Checkout, format!("Checkout · {instance}")))
                .chain(
                    services
                        .into_iter()
                        .map(|s| (PanelRoot::Service(s.clone()), s)),
                )
                .collect();
        let app = cx.entity().downgrade();
        let ui = ui.clone();
        let current = root.clone();
        Popover::new("files-root-menu")
            .anchor(gpui_kit::Anchor::TopLeft)
            .trigger_with(move |_, _, _| trigger)
            .content(move |_, _, cx| {
                let popover = cx.entity().downgrade();
                let p = ui.p;
                let mut menu = div()
                    .w(px(240.))
                    .flex()
                    .flex_col()
                    .p(space::S2)
                    .rounded(radius::CONTROL)
                    .bg(p.surface)
                    .hairline(p.border);
                for (i, (choice, label)) in choices.iter().enumerate() {
                    let app = app.clone();
                    let popover = popover.clone();
                    let pick = choice.clone();
                    menu = menu.child(
                        div()
                            .id(("files-root-choice", i))
                            .h(px(28.))
                            .px(space::S4)
                            .flex()
                            .items_center()
                            .rounded(px(2.))
                            .cursor_pointer()
                            .type_step(text::BODY)
                            .text_color(p.text_primary)
                            .when(*choice == current, |row| row.bg(p.selection))
                            .hover(move |row| row.bg(p.surface_1))
                            .child(label.clone())
                            .on_click(move |_, window, cx| {
                                let _ = popover.update(cx, |pop, cx| pop.dismiss(window, cx));
                                let _ = app.update(cx, |app, cx| {
                                    app.files_panel.root = Some(pick.clone());
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn checkout_tree_view(&mut self, d: &DetailView, ui: &Ui, cx: &mut Context<Self>) -> Div {
        let p = ui.p;
        let Some(root) = self.checkout_root(d) else {
            return div()
                .px(space::S6)
                .type_step(text::BODY)
                .text_color(p.text_secondary)
                .child("This instance has no checkout to browse.");
        };
        let why = match self.tree_children(&root, "", cx) {
            None => Some("Reading the checkout…".to_owned()),
            Some(Err(why)) => Some(why.clone()),
            Some(Ok(_)) => None,
        };
        if let Some(why) = why {
            return div()
                .px(space::S6)
                .type_step(text::BODY)
                .text_color(p.text_secondary)
                .child(why);
        }
        let edited: BTreeSet<String> = self.changed_paths();
        let filter = self.files_panel.filter.to_lowercase();
        let rows = self.tree_rows(&root, cx);
        let selected = self.files_panel.selected.clone();
        let mut list = div().id("files-tree").flex().flex_col().px(space::S2);
        for (i, (depth, entry)) in rows.into_iter().enumerate() {
            if !filter.is_empty() && !entry.dir && !entry.name.to_lowercase().contains(&filter) {
                continue;
            }
            let role = checkout_tree::role(&entry.path);
            let generated = role == Role::Generated;
            let expanded = self.files_panel.expanded.contains(&entry.path);
            let is_selected = selected.as_deref() == Some(entry.path.as_str());
            let status = if generated && entry.dir && entry.path.matches('/').count() == 1 {
                Some("read-only")
            } else if role == Role::Hack && edited.contains(&entry.path) {
                Some("edited")
            } else {
                None
            };
            let fg = if generated {
                p.text_muted
            } else {
                p.text_primary
            };
            let open_root = root.clone();
            let open_entry = entry.clone();
            list = list.child(
                div()
                    .id(("files-row", i))
                    .h(px(ROW))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(space::S2)
                    .pl(px(8. + INDENT * depth as f32))
                    .pr(space::S4)
                    .rounded(radius::CONTROL)
                    .cursor_pointer()
                    .when(is_selected, |row| row.bg(p.selection))
                    .when(!is_selected, move |row| {
                        row.hover(move |row| row.bg(p.surface_1))
                    })
                    .type_step(if role == Role::Hack {
                        text::BODY_STRONG
                    } else {
                        text::BODY
                    })
                    .text_color(fg)
                    .child(div().w(px(12.)).flex_none().children(entry.dir.then(|| {
                        icon(
                            if expanded {
                                Glyph::ChevronDown
                            } else {
                                Glyph::ChevronRight
                            },
                            px(12.),
                            p.text_muted,
                        )
                    })))
                    .child(icon(
                        if entry.dir {
                            Glyph::Directory
                        } else if generated {
                            Glyph::Lock
                        } else {
                            Glyph::FileText
                        },
                        size::ICON,
                        if generated {
                            p.text_muted
                        } else {
                            p.text_secondary
                        },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(entry.name.clone()),
                    )
                    .children(status.map(|s| {
                        div()
                            .flex_none()
                            .type_step(text::SMALL)
                            .text_color(p.text_secondary)
                            .child(s)
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_tree_entry(open_root.clone(), open_entry.clone(), cx);
                    }))
                    .test_support(),
            );
        }
        let notice = self.files_panel.notice.clone();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .children(notice.map(|why| {
                div()
                    .id("files-notice")
                    .px(space::S6)
                    .pb(space::S2)
                    .type_step(text::SMALL)
                    .text_color(p.states.failed.fg)
                    .child(why)
                    .test_support()
            }))
            .child(
                div()
                    .id("files-tree-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(list),
            )
    }

    /// Hack files with uncommitted changes, by checkout-relative path.
    fn changed_paths(&self) -> BTreeSet<String> {
        self.changes_files()
            .into_iter()
            .map(|path| path.trim_start_matches("./").to_owned())
            .collect()
    }
}

impl HackApp {
    /// Fixtures: an example checkout for the panel, with the Hack config
    /// selected and marked edited.
    pub(crate) fn show_files_panel_fixture(&mut self) {
        let root = std::env::temp_dir().join(format!("hack-files-fixture-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in [".hack/.internal", "packages/api", "src"] {
            let _ = std::fs::create_dir_all(root.join(dir));
        }
        for (file, body) in [
            (".hack/hack.config.json", "{}\n"),
            (".hack/.internal/compose.yml", "services: {}\n"),
            (".gitignore", "node_modules\n"),
            ("bun.lock", "{}\n"),
            ("package.json", "{}\n"),
            ("README.md", "# example\n"),
        ] {
            let _ = std::fs::write(root.join(file), body);
        }
        if let Some(key) = self.model.selected_key() {
            self.files_panel = FilesPanel::fresh(key);
        }
        self.prime_files_tree(&root);
        self.files_panel.fixture_root = Some(root);
        self.files_panel.selected = Some(".hack/hack.config.json".into());
        self.show_changes_fixture("changes-dirty");
        // The panel sits beside Services; Changes only supplies "edited".
        self.tab = crate::project_header::TAB_SERVICES;
    }

    /// Fixtures: show a service as the panel's root.
    #[cfg(feature = "screenshots")]
    pub(crate) fn show_files_panel_service(&mut self, service: &str) {
        self.files_panel.root = Some(PanelRoot::Service(service.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_panel_opens_the_checkout_with_hack_expanded() {
        let panel = FilesPanel::fresh(InstanceKey::project("acme-web"));
        assert_eq!(panel.root, Some(PanelRoot::Checkout));
        assert!(panel.expanded.contains(".hack"));
    }
}

#[cfg(all(test, feature = "screenshots"))]
mod window_tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, Entity, HeadlessAppContext, WindowOptions};
    use hack_desktop_core::fixtures::{self, Fixture};
    use hack_desktop_core::source::FixtureSource;

    use crate::view::HackApp;

    fn open() -> (HeadlessAppContext, Entity<HackApp>) {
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
        let (_, app) = cx
            .update(|cx| {
                gpui_kit::open_window(options, cx, |window, cx| {
                    cx.new(|cx| {
                        let mut app = HackApp::new(
                            Arc::new(FixtureSource(Fixture::Running)),
                            false,
                            window,
                            cx,
                        );
                        app.select(fixtures::selected(Fixture::Running));
                        app.show_files_panel_fixture();
                        app
                    })
                })
            })
            .expect("open a headless window");
        (cx, app)
    }

    /// The visible rows once background reads have landed.
    fn paths(cx: &mut HeadlessAppContext, app: &Entity<HackApp>) -> Vec<String> {
        let rows = |cx: &mut HeadlessAppContext| {
            cx.update(|cx| {
                app.update(cx, |a, cx| {
                    let root = a.files_panel.fixture_root.clone().unwrap();
                    a.tree_rows(&root, cx)
                        .into_iter()
                        .map(|(_, e)| e.path)
                        .collect::<Vec<_>>()
                })
            })
        };
        for _ in 0..4 {
            let _ = rows(cx);
            cx.run_until_parked();
        }
        rows(cx)
    }

    #[test]
    fn files_made_outside_show_after_opening_the_panel_or_the_folder() {
        let (mut cx, app) = open();
        let root = cx.update(|cx| app.read(cx).files_panel.fixture_root.clone().unwrap());
        assert!(paths(&mut cx, &app).contains(&"src".to_owned()));
        std::fs::write(root.join("NEW.md"), "new\n").unwrap();
        std::fs::write(root.join("src/new.ts"), "\n").unwrap();
        assert!(
            !paths(&mut cx, &app).contains(&"NEW.md".to_owned()),
            "the listing is cached between frames"
        );
        // Opening the panel reads the checkout again.
        cx.update(|cx| {
            app.update(cx, |a, cx| {
                a.files_panel_open = false;
                a.toggle_files_panel(cx);
            })
        });
        assert!(paths(&mut cx, &app).contains(&"NEW.md".to_owned()));
        // Opening a folder reads that folder again.
        let _ = paths(&mut cx, &app);
        let src = cx.update(|cx| {
            app.update(cx, |a, cx| {
                let root = a.files_panel.fixture_root.clone().unwrap();
                a.tree_rows(&root, cx)
                    .into_iter()
                    .find(|(_, e)| e.path == "src")
                    .unwrap()
                    .1
            })
        });
        std::fs::write(root.join("src/later.ts"), "\n").unwrap();
        cx.update(|cx| app.update(cx, |a, cx| a.open_tree_entry(root.clone(), src, cx)));
        let listed = paths(&mut cx, &app);
        assert!(listed.contains(&"src/later.ts".to_owned()), "{listed:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn switching_instances_never_reuses_a_read_generation() {
        let (mut cx, app) = open();
        let seen = cx.update(|cx| {
            app.update(cx, |a, _| {
                let a_key = a.files_panel.key.clone().unwrap();
                let start = a.files_panel.generation;
                a.panel_for(&hack_desktop_core::viewmodel::InstanceKey::project("other"));
                a.panel_for(&a_key);
                (start, a.files_panel.generation)
            })
        });
        assert!(
            seen.1 > seen.0,
            "back on A, an older read of A cannot land: {seen:?}"
        );
    }

    #[test]
    fn a_moved_checkout_is_read_again() {
        let (mut cx, app) = open();
        let first = cx.update(|cx| app.read(cx).files_panel.fixture_root.clone().unwrap());
        assert!(paths(&mut cx, &app).contains(&"src".to_owned()));
        // Same instance, another checkout root (another CLI install).
        let moved = first.with_extension("moved");
        let _ = std::fs::remove_dir_all(&moved);
        std::fs::create_dir_all(moved.join("elsewhere")).unwrap();
        cx.update(|cx| app.update(cx, |a, _| a.files_panel.fixture_root = Some(moved.clone())));
        let listed = paths(&mut cx, &app);
        assert_eq!(listed, ["elsewhere"], "no listing from the old checkout");
        let _ = std::fs::remove_dir_all(&moved);
        let _ = std::fs::remove_dir_all(&first);
    }

    #[test]
    fn directories_are_read_in_the_background() {
        let (mut cx, app) = open();
        let first = cx.update(|cx| {
            app.update(cx, |a, cx| {
                a.reread_files_tree();
                let root = a.files_panel.fixture_root.clone().unwrap();
                let rows = a.tree_rows(&root, cx).len();
                (rows, a.files_panel.reading.contains(""))
            })
        });
        assert_eq!(first, (0, true), "the frame does not wait for the disk");
        assert!(paths(&mut cx, &app).contains(&"src".to_owned()));
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_open_says_so_on_the_panel() {
        let (mut cx, app) = open();
        let root = cx.update(|cx| app.read(cx).files_panel.fixture_root.clone().unwrap());
        let outside = root.with_extension("outside");
        std::fs::write(&outside, "x").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("linked.md")).unwrap();
        let entry = hack_desktop_core::checkout_tree::TreeEntry {
            name: "linked.md".into(),
            path: "linked.md".into(),
            dir: false,
        };
        cx.update(|cx| app.update(cx, |a, cx| a.open_tree_entry(root.clone(), entry, cx)));
        cx.run_until_parked();
        let notice = cx.update(|cx| app.read(cx).files_panel.notice.clone());
        assert_eq!(
            notice.as_deref(),
            Some("This file is outside the checkout or behind a link.")
        );
        let _ = std::fs::remove_file(&outside);
        let _ = std::fs::remove_dir_all(&root);
    }
}
