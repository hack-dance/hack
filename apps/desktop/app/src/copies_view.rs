//! The project's Instances tab (formerly "Copies").

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::{
    Context, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, Stateful,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div,
};
use hack_desktop_core::source::{
    CopiesError, CopiesObservation, CopiesReport, CopyCheckout, ProjectCopy,
};
use hack_desktop_core::state::Action;
use hack_desktop_core::viewmodel::{DetailView, InstanceKey, ListView, Row};
use hack_desktop_ui::components::glyph_icon;
use hack_desktop_ui::{
    components::{StyledExt as _, Ui, action_button, dot, icon, icon_button, neutral_pill},
    icons::Glyph,
    status::Status,
    tokens::{radius, size as tokens_size, space, text},
};

use crate::view::HackApp;

/// The detail tab index of Instances.
pub(crate) const COPIES_TAB: usize = 3;

/// The one line under the tab title.
pub(crate) const INSTANCES_EXPLAINER: &str = "Copies of this project that run side by side: the main checkout, branch instances and worktrees.";

const INSTANCE_COL_FRACTION: f32 = 0.22;

mod size {
    pub use super::tokens_size::{ICON, TABLE_ROW};
    use gpui_kit::{Pixels, px};
    pub const STATE_COL: Pixels = px(120.);
    pub const BACKEND_COL: Pixels = px(84.);
    pub const ACTIONS_COL: Pixels = px(92.);
}

/// The main checkout's own instance (not a branch instance).
fn is_base(copy: &ProjectCopy) -> bool {
    copy.instance.is_none() && copy.checkout.kind == "primary"
}

/// A checkout path compared by what it names: canonical when it exists,
/// otherwise as written without a trailing slash.
fn same_checkout(a: &str, b: &str) -> bool {
    let norm = |p: &str| {
        std::fs::canonicalize(p).map_or_else(
            |_| p.trim_end_matches('/').to_owned(),
            |c| c.to_string_lossy().into_owned(),
        )
    };
    a.trim_end_matches('/') == b.trim_end_matches('/') || norm(a) == norm(b)
}

/// The list's key for a reported copy: the base instance, or the instance
/// with that name at that checkout. `None` when the list does not show that
/// exact instance (yet): the row then offers no Stop or Logs, never another
/// checkout's instance.
fn instance_key(row: &Row, copy: &ProjectCopy) -> Option<InstanceKey> {
    if is_base(copy) {
        return Some(row.key.clone());
    }
    let root = copy.checkout.root.as_str();
    let named: Vec<_> = row
        .branches
        .iter()
        .filter(|b| b.key.branch.as_deref() == copy.instance.as_deref())
        .collect();
    if let Some(b) = named.iter().find(|b| {
        b.checkout
            .as_deref()
            .is_some_and(|c| same_checkout(c, root))
    }) {
        return Some(b.key.clone());
    }
    // The list may not know who owns a branch instance; one such instance
    // with this name, and no other, is the reported one.
    match named.as_slice() {
        [only] if copy.instance.is_some() && only.checkout.is_none() => Some(only.key.clone()),
        _ => None,
    }
}

/// The report's state for an instance: its own words, plus the per-service
/// states `hack ps` passes through (health, port checks, Docker exits).
fn copy_status(state: &str) -> Status {
    match state {
        "running" | "healthy" => Status::Running,
        "degraded" | "unhealthy" | "port-down" => Status::Degraded,
        "failed" | "failed_start" | "dead" => Status::Failed,
        "stopped" | "not_started" | "not_created" | "created" | "exited (0)" => Status::Stopped,
        "starting" | "stopping" | "restarting" => Status::Busy,
        exited if exited.starts_with("exited (") => Status::Failed,
        _ => Status::Unknown,
    }
}

/// "not_started" → "Not started".
fn state_label(state: &str) -> String {
    let words = state.replace('_', " ");
    let mut chars = words.chars();
    chars.next().map_or_else(
        || "Unknown".into(),
        |first| first.to_uppercase().chain(chars).collect(),
    )
}

fn row_icon(id: impl Into<ElementId>, glyph: Glyph, label: &'static str, ui: &Ui) -> Stateful<Div> {
    icon_button(id, glyph, ui).tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
}

#[derive(Default)]
pub(crate) struct CopiesPane {
    result: Option<Result<CopiesReport, CopiesError>>,
    pending: Option<Task<()>>,
}

impl HackApp {
    pub(crate) fn refresh_copies_if_open(&mut self, cx: &mut Context<Self>) {
        self.copies = CopiesPane::default();
        if self.tab == COPIES_TAB && self.live {
            self.read_copies(cx);
        }
    }

    fn read_copies(&mut self, cx: &mut Context<Self>) {
        let Some((root, native)) = self.selected_root() else {
            return;
        };
        if self.copies.pending.is_some() || !self.live {
            return;
        }
        self.copies.result = None;
        let source = self.source.pinned().unwrap_or_else(|| self.source.clone());
        self.copies.pending = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { source.copies(&root, native) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.copies.result = Some(result);
                this.copies.pending = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The Instances tab: every copy of this project Hack can run side by
    /// side (the main checkout, branch instances, worktrees), one row each,
    /// laid out like the Services table. Rows come from `hack ps --copies`;
    /// actions use the list's instance keys.
    pub(crate) fn copies_view(
        &self,
        list: &ListView,
        detail: &DetailView,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = ui.p;
        let check_again =
            self.live && self.copies.pending.is_none() && self.selected_root().is_some();
        let mut refresh = action_button(
            "refresh-copies",
            Glyph::Restart,
            "Check again",
            check_again,
            ui,
        );
        if check_again {
            refresh = refresh.on_click(cx.listener(|this, _, _, cx| this.read_copies(cx)));
        }
        let header = div()
            .flex()
            .items_center()
            .gap(space::S4)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .type_step(text::SMALL)
                    .text_color(p.text_secondary)
                    .child(INSTANCES_EXPLAINER),
            )
            .child(refresh);
        let pane = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .px(space::S8)
            .pb(space::S5)
            .gap(space::S5)
            .child(header);
        let note = |message: String| {
            div()
                .type_step(text::BODY)
                .text_color(p.text_secondary)
                .child(message)
        };
        let report = match &self.copies.result {
            None if self.copies.pending.is_some() || !self.live => {
                return pane.child(note("Reading instances…".into()));
            }
            None => {
                return pane.child(note(
                    "Select a project with a known checkout to read its instances.".into(),
                ));
            }
            Some(Err(error)) => {
                return pane.child(note(format!("{} {}", error.reason, error.hint)));
            }
            Some(Ok(report)) => report,
        };
        let project = list
            .running
            .iter()
            .chain(&list.stopped)
            .find(|row| row.name == detail.name);
        let others = report.copies.iter().filter(|copy| !is_base(copy)).count();
        let mut pane = pane;
        if !report.observation.ok {
            let reason = report
                .observation
                .code
                .as_deref()
                .unwrap_or("status unavailable");
            pane = pane.child(
                div()
                    .type_step(text::SMALL)
                    .text_color(p.states.degraded.fg)
                    .child(format!("Some states could not be read ({reason}).")),
            );
        }
        if others == 0 {
            return pane.child(
                div()
                    .id("instances-empty")
                    .flex()
                    .flex_col()
                    .gap(space::S3)
                    .p(space::S6)
                    .rounded(radius::PANEL)
                    .hairline(p.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S4)
                            .type_step(text::BODY_STRONG)
                            .text_color(p.text_primary)
                            .child(icon(Glyph::Branch, size::ICON, p.text_secondary))
                            .child("Only the main instance is running"),
                    )
                    .child(
                        div()
                            .type_step(text::BODY)
                            .text_color(p.text_secondary)
                            .child(
                                "To run another branch next to it, with its own URL and \
                                 containers, run this in a worktree or checkout of that branch:",
                            ),
                    )
                    .child(
                        div()
                            .self_start()
                            .px(space::S5)
                            .py(space::S2)
                            .rounded(radius::CONTROL)
                            .bg(p.surface_1)
                            .font_family(ui.mono.clone())
                            .type_step(text::MONO)
                            .text_color(p.text_primary)
                            .child("hack up --branch <name>"),
                    ),
            );
        }
        let column = gpui_kit::relative(INSTANCE_COL_FRACTION);
        let table_header = div()
            .h(gpui_kit::px(26.))
            .flex()
            .items_center()
            .type_step(text::SMALL)
            .text_color(p.text_muted)
            .child(div().w(column).flex_none().child("INSTANCE"))
            .child(div().w(size::STATE_COL).flex_none().child("STATE"))
            .child(div().w(size::BACKEND_COL).flex_none().child("BACKEND"))
            .child(div().flex_1().min_w_0().child("PATH"))
            .child(div().w(column).flex_none().pl(space::S4).child("URL"))
            .child(div().w(size::ACTIONS_COL).flex_none());
        let mut table = div().flex().flex_col().child(table_header);
        for (i, copy) in report.copies.iter().enumerate() {
            let key = project.and_then(|row| instance_key(row, copy));
            let current = key.as_ref() == Some(&detail.key);
            table = table.child(self.instance_row(i, copy, key, current, ui, cx));
        }
        pane.child(
            div()
                .id("copies-list")
                .min_h_0()
                .overflow_y_scroll()
                .child(table),
        )
    }

    fn instance_row(
        &self,
        i: usize,
        copy: &ProjectCopy,
        key: Option<InstanceKey>,
        current: bool,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = ui.p;
        let status = copy_status(&copy.state);
        let name = if is_base(copy) {
            "main".to_owned()
        } else {
            copy.instance
                .clone()
                .or_else(|| copy.branch.clone())
                .unwrap_or_else(|| copy.checkout.name.clone())
        };
        // The branch only when the instance name does not already say it
        // (`feature/search` runs as `feature-search`).
        let branch = copy
            .branch
            .clone()
            .filter(|b| b.replace('/', "-") != name && *b != name)
            .map(|b| format!("branch {b}"));
        let glyph = if copy.checkout.kind == "worktree" {
            Glyph::Worktree
        } else {
            Glyph::Branch
        };
        let column = gpui_kit::relative(INSTANCE_COL_FRACTION);
        let url = copy.address.clone();
        let mut actions = div()
            .w(size::ACTIONS_COL)
            .flex_none()
            .flex()
            .justify_end()
            .gap(space::S1);
        if let Some(url) = url.clone() {
            actions = actions.child(
                row_icon(
                    ("instance-open", i),
                    Glyph::ExternalLink,
                    "Open in browser",
                    ui,
                )
                .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        if let Some(key) = key.clone() {
            if status == Status::Running || status == Status::Degraded {
                let key = key.clone();
                actions = actions.child(
                    row_icon(("instance-stop", i), Glyph::Stop, "Stop", ui).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.select_instance(key.clone(), cx);
                            this.run_action(Action::Stop, cx);
                        },
                    )),
                );
            }
            actions = actions.child(
                row_icon(("instance-logs", i), Glyph::Logs, "Logs", ui).on_click(cx.listener(
                    move |this, _, window, cx| this.show_instance_logs(key.clone(), window, cx),
                )),
            );
        }
        let mut row = div()
            .id(("instance", i))
            .h(size::TABLE_ROW)
            .flex_none()
            .flex()
            .items_center()
            .hairline_t(p.border)
            .type_step(text::BODY)
            .text_color(p.text_primary)
            .child(
                div()
                    .w(column)
                    .flex_none()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(space::S4)
                    .child(glyph_icon(glyph, size::ICON, p.text_secondary))
                    .child(div().truncate().child(name))
                    .children(current.then(|| neutral_pill("current", ui)))
                    .children(branch.map(|b| {
                        div()
                            .min_w_0()
                            .truncate()
                            .type_step(text::SMALL)
                            .text_color(p.text_muted)
                            .child(b)
                    })),
            )
            .child(
                div()
                    .w(size::STATE_COL)
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(space::S3)
                    .child(dot(status, ui))
                    .child(
                        div()
                            .truncate()
                            .text_color(p.text_secondary)
                            .child(state_label(&copy.state)),
                    ),
            )
            .child(
                div()
                    .w(size::BACKEND_COL)
                    .flex_none()
                    .text_color(p.text_secondary)
                    .child(copy.backend.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(ui.mono.clone())
                    .type_step(text::MONO)
                    .text_color(p.text_secondary)
                    .child(crate::sidebar_view::short_path(&copy.checkout.root)),
            )
            .child(
                div()
                    .w(column)
                    .flex_none()
                    .min_w_0()
                    .pl(space::S4)
                    .truncate()
                    .font_family(ui.mono.clone())
                    .type_step(text::MONO)
                    .text_color(if url.is_some() {
                        p.text_secondary
                    } else {
                        p.text_muted
                    })
                    .child(
                        url.as_deref()
                            .map_or("—", |u| {
                                u.trim_start_matches("https://")
                                    .trim_start_matches("http://")
                            })
                            .to_owned(),
                    ),
            )
            .child(actions);
        if let Some(key) = key.filter(|_| !current) {
            row = row
                .cursor_pointer()
                .hover(move |row| row.bg(p.surface_1))
                .on_click(cx.listener(move |this, _, _, cx| this.select_instance(key.clone(), cx)));
        }
        row.test_support()
    }

    /// Select an instance and show its logs in the bottom drawer (the
    /// Logs tab on builds without the drawer).
    pub(crate) fn show_instance_logs(
        &mut self,
        key: InstanceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_instance(key, cx);
        #[cfg(hack_terminal)]
        self.show_instance_terminal_logs(window, cx);
        #[cfg(not(hack_terminal))]
        {
            let _ = window;
            self.set_tab(1, cx);
        }
    }

    pub(crate) fn show_copies_fixture(&mut self, name: &str) {
        self.tab = COPIES_TAB;
        let partial = name == "copies-partial";
        let copies = if name == "copies-empty" {
            vec![]
        } else {
            vec![
                ProjectCopy {
                    branch: Some("main".into()),
                    checkout: CopyCheckout {
                        name: "primary".into(),
                        root: "/work/storefront".into(),
                        kind: "primary".into(),
                    },
                    instance: None,
                    backend: "compose".into(),
                    state: "running".into(),
                    address: Some("https://storefront.hack".into()),
                },
                ProjectCopy {
                    branch: Some("feature/search".into()),
                    checkout: CopyCheckout {
                        name: "feature/search".into(),
                        root: "/work/storefront-search".into(),
                        kind: "worktree".into(),
                    },
                    instance: Some("feature-search".into()),
                    backend: "compose".into(),
                    state: if partial { "unknown" } else { "running" }.into(),
                    address: (!partial).then(|| "https://feature-search.storefront.hack".into()),
                },
            ]
        };
        self.copies.result = match name {
            "copies-loading" => None,
            "copies-error" => Some(Err(CopiesError {
                reason: "E_USAGE: This Hack CLI does not support ps --copies.".into(),
                hint: "Select a newer Hack CLI.".into(),
            })),
            _ => Some(Ok(CopiesReport {
                copies,
                observation: CopiesObservation {
                    ok: !partial,
                    code: partial.then(|| "E_TIMEOUT".into()),
                },
            })),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(instance: Option<&str>, kind: &str, root: &str) -> ProjectCopy {
        ProjectCopy {
            branch: instance.map(str::to_owned),
            checkout: CopyCheckout {
                name: "c".into(),
                root: root.into(),
                kind: kind.into(),
            },
            instance: instance.map(str::to_owned),
            backend: "compose".into(),
            state: "running".into(),
            address: None,
        }
    }

    #[test]
    fn states_read_as_words_with_a_matching_dot() {
        assert_eq!(state_label("not_started"), "Not started");
        assert_eq!(state_label(""), "Unknown");
        assert_eq!(copy_status("running"), Status::Running);
        assert_eq!(copy_status("not_started"), Status::Stopped);
        assert_eq!(copy_status("something new"), Status::Unknown);
        // What `hack ps --copies` passes through from its services.
        assert_eq!(copy_status("healthy"), Status::Running);
        assert_eq!(copy_status("unhealthy"), Status::Degraded);
        assert_eq!(copy_status("port-down"), Status::Degraded);
        assert_eq!(copy_status("restarting"), Status::Busy);
        assert_eq!(copy_status("exited (0)"), Status::Stopped);
        assert_eq!(copy_status("exited (137)"), Status::Failed);
    }

    #[test]
    fn copies_map_to_the_list_instances_that_can_act_on_them() {
        use hack_desktop_core::fixtures::{self, Fixture};
        use hack_desktop_core::viewmodel::AppModel;
        let mut model = AppModel::new();
        let t = model.begin_refresh();
        assert!(model.finish_refresh(t, fixtures::snapshot(Fixture::Branches)));
        let list = model.list();
        let row = list
            .running
            .iter()
            .chain(&list.stopped)
            .find(|r| r.name == "storefront")
            .unwrap();
        let base = copy(None, "primary", "/work/storefront");
        assert!(is_base(&base));
        assert_eq!(instance_key(row, &base), Some(row.key.clone()));
        let branch = copy(Some("feature-search"), "primary", "/work/storefront");
        assert_eq!(
            instance_key(row, &branch).and_then(|k| k.branch),
            Some("feature-search".into())
        );
        // A worktree's base instance (no branch) is keyed by its checkout.
        let mut worktree_row = row.clone();
        let mut base_branch = worktree_row.branches[0].clone();
        base_branch.key = InstanceKey {
            project: "storefront".into(),
            branch: None,
            checkout: Some("/work/storefront-wt".into()),
        };
        base_branch.checkout = Some("/work/storefront-wt".into());
        worktree_row.branches.push(base_branch.clone());
        assert_eq!(
            instance_key(
                &worktree_row,
                &copy(None, "worktree", "/work/storefront-wt/")
            ),
            Some(base_branch.key)
        );
        // The same instance name at another checkout is not this copy.
        let mut elsewhere = row.clone();
        for b in &mut elsewhere.branches {
            if b.key.branch.as_deref() == Some("feature-search") {
                b.checkout = Some("/work/checkout-a".into());
            }
        }
        assert_eq!(
            instance_key(
                &elsewhere,
                &copy(Some("feature-search"), "worktree", "/work/checkout-b")
            ),
            None
        );
        assert!(
            instance_key(
                &elsewhere,
                &copy(Some("feature-search"), "worktree", "/work/checkout-a/")
            )
            .is_some()
        );
        // A copy the list does not show offers no Stop or Logs.
        assert_eq!(
            instance_key(row, &copy(Some("gone"), "worktree", "/x")),
            None
        );
    }
}
