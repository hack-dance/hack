//! The project header: one 48 px identity row and one 36 px tab row, the
//! same height on every tab, plus at most one 36 px notice line.
//!
//! The identity row holds the project name, the instance switcher (the same
//! selection as the sidebar), the state, the URL and the actions (Open,
//! Restart, Stop or Start, and a menu). Everything that used to stack under
//! the header (the last action error, a reason, Doctor findings, a slow
//! action, progress) folds into the one notice line, worst first.

use gpui_kit::base::{Popover, TestSupportExt as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, Div, IntoElement, KeyBinding, ParentElement as _, Stateful,
    Styled as _, div, prelude::*, px,
};
use hack_desktop_core::state::{Action, ProjectState};
use hack_desktop_core::viewmodel::{DetailView, InstanceKey, ListView, Row};
use hack_desktop_ui::components::{
    StyledExt as _, Ui, action_button, always_on_switch, dot, glyph_icon, icon, icon_button,
    primary_button,
};
use hack_desktop_ui::icons::Glyph;
use hack_desktop_ui::status::Status;
use hack_desktop_ui::tokens::{radius, space, text};

use crate::view::HackApp;

gpui_kit::actions!(
    hack_desktop,
    [
        ShowServices,
        ShowInstances,
        ShowEnv,
        ShowConfig,
        ToggleLogs,
        ToggleFiles
    ]
);

/// Identity row and tab row heights.
pub(crate) const IDENTITY_ROW: f32 = 48.;
pub(crate) const TAB_ROW: f32 = 36.;
/// The one optional line under the tabs.
pub(crate) const NOTICE_ROW: f32 = 36.;
/// Open, Restart, Stop and Start share one size.
const ACTION_W: f32 = 88.;
const ACTION_H: f32 = 28.;

/// Services, Instances | Env, Config: views only. Logs lives in the drawer,
/// Files in a side panel, Add service on Services, Changes in Config.
pub(crate) const TAB_SERVICES: usize = 0;
pub(crate) const TAB_ENV: usize = 2;
pub(crate) const TAB_CATALOG: usize = 5;
pub(crate) const TAB_CHANGES: usize = 6;

/// The tabs in order, with the divider before the first "define" tab.
pub(crate) fn tabs() -> [(usize, &'static str); 4] {
    [
        (TAB_SERVICES, "Services"),
        (crate::copies_view::COPIES_TAB, "Instances"),
        (TAB_ENV, "Env"),
        (crate::config_view::TAB, "Config"),
    ]
}

/// The tab a view belongs under: Add service is part of Services, the
/// uncommitted-files list part of Config.
pub(crate) fn tab_of(view: usize) -> usize {
    match view {
        TAB_CATALOG => TAB_SERVICES,
        TAB_CHANGES => crate::config_view::TAB,
        other => other,
    }
}

pub(crate) fn bind_keys(cx: &mut gpui_kit::App) {
    if cfg!(target_os = "macos") {
        // A focused service keeps its own Cmd-1..5 (Info … Files).
        let outside = Some("!ServiceDetails");
        cx.bind_keys([
            KeyBinding::new("cmd-1", ShowServices, outside),
            KeyBinding::new("cmd-2", ShowInstances, outside),
            KeyBinding::new("cmd-3", ShowEnv, outside),
            KeyBinding::new("cmd-4", ShowConfig, outside),
            KeyBinding::new("cmd-l", ToggleLogs, None),
            KeyBinding::new("cmd-b", ToggleFiles, None),
        ]);
    } else {
        // Plain Ctrl chords stay with a focused terminal, and a focused
        // service keeps its own Ctrl-1..5.
        let outside = Some("!Terminal && !ServiceDetails");
        cx.bind_keys([
            KeyBinding::new("ctrl-1", ShowServices, outside),
            KeyBinding::new("ctrl-2", ShowInstances, outside),
            KeyBinding::new("ctrl-3", ShowEnv, outside),
            KeyBinding::new("ctrl-4", ShowConfig, outside),
            KeyBinding::new("ctrl-shift-l", ToggleLogs, None),
            KeyBinding::new("ctrl-shift-b", ToggleFiles, None),
        ]);
    }
}

/// The key hint at the right of the tab row.
fn key_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘1–4 · ⌘L logs · ⌘B files"
    } else {
        "Ctrl 1–4 · Ctrl⇧L logs · Ctrl⇧B files"
    }
}

/// "Running · 5 of 5", "Degraded · 2 of 5 down", "Failed to start · api",
/// "Restarting · 3 of 5 running", "Stopped".
pub(crate) fn state_label(d: &DetailView, restarting: bool) -> String {
    let total = d.services.len();
    let running = d.services.iter().filter(|s| s.running).count();
    match &d.state {
        ProjectState::Starting if total > 0 => format!("Starting · {running} of {total} running"),
        ProjectState::Warming => d.state.label(),
        ProjectState::Stopping => "Stopping".into(),
        _ if restarting && total > 0 => format!("Restarting · {running} of {total} running"),
        ProjectState::Running { .. } if total > 0 => format!("Running · {running} of {total}"),
        ProjectState::Degraded { down } if total > 0 => {
            format!("Degraded · {} of {total} down", down.len())
        }
        ProjectState::FailedStart { services } if !services.is_empty() => {
            format!("Failed to start · {}", services.join(", "))
        }
        other => other.label(),
    }
}

/// What the one notice line says, worst first: failed, degraded, busy,
/// Doctor findings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Notice {
    Failed(String),
    Degraded(String),
    Busy(String),
    /// Why the state can't be read (`Status unknown` alone hides it).
    Info(String),
    Doctor(usize),
}

pub(crate) struct NoticeInput<'a> {
    pub last_error: Option<&'a str>,
    pub state: &'a ProjectState,
    pub reason: Option<&'a str>,
    pub progress: Option<&'a str>,
    pub slow: Option<&'a str>,
    pub busy: bool,
    pub doctor_findings: usize,
    /// Always-on: paused, or start at login stopped retrying. Branch
    /// instances report this only here, not through their state.
    pub always_on: Option<(hack_desktop_core::machine::Tone, &'a str)>,
}

pub(crate) fn notice(input: &NoticeInput<'_>) -> Option<Notice> {
    let first = |text: &str| text.lines().next().unwrap_or_default().trim().to_owned();
    if let Some(error) = input.last_error.filter(|e| !e.trim().is_empty()) {
        return Some(Notice::Failed(first(error)));
    }
    if let ProjectState::FailedStart { services } = input.state {
        let text = input.reason.map_or_else(
            || format!("Failed to start: {}", services.join(", ")),
            first,
        );
        return Some(Notice::Failed(text));
    }
    if let ProjectState::Degraded { down } = input.state {
        let doctor = match input.doctor_findings {
            0 => String::new(),
            1 => " Doctor found 1 issue for this project.".into(),
            n => format!(" Doctor found {n} issues for this project."),
        };
        let who = match down.as_slice() {
            [] => "Some services".to_owned(),
            [one] => one.clone(),
            many => format!(
                "{} and {}",
                many[..many.len() - 1].join(", "),
                many[many.len() - 1]
            ),
        };
        let verb = if down.len() == 1 { "is" } else { "are" };
        return Some(Notice::Degraded(format!("{who} {verb} down.{doctor}")));
    }
    if let Some(reason) = input
        .reason
        .filter(|_| matches!(input.state, ProjectState::NeedsAttention { .. }))
    {
        return Some(Notice::Degraded(first(reason)));
    }
    if let Some((tone, note)) = input.always_on {
        use hack_desktop_core::machine::Tone;
        match tone {
            Tone::Problem => return Some(Notice::Failed(first(note))),
            Tone::Attention | Tone::Unknown => return Some(Notice::Degraded(first(note))),
            // Plain "Always on" is the switch in the ⋯ menu, not news.
            Tone::Ok => {}
        }
    }
    if input.busy
        && let Some(text) = input.slow.or(input.progress)
    {
        return Some(Notice::Busy(first(text)));
    }
    if let Some(reason) = input
        .reason
        .filter(|_| matches!(input.state, ProjectState::Unknown { .. }))
    {
        return Some(Notice::Info(first(reason)));
    }
    (input.doctor_findings > 0).then_some(Notice::Doctor(input.doctor_findings))
}

/// The instances of a project in sidebar order: main, then branch instances
/// and worktrees with an instance, each with the folder it runs from.
fn instances(row: &Row) -> Vec<(InstanceKey, String, Glyph, Option<String>)> {
    std::iter::once((
        row.key.clone(),
        "main".to_owned(),
        Glyph::Branch,
        row.root.clone(),
    ))
    .chain(row.branches.iter().map(|b| {
        (
            b.key.clone(),
            b.branch.clone(),
            if b.worktree {
                Glyph::Worktree
            } else {
                Glyph::Branch
            },
            b.checkout.clone(),
        )
    }))
    .collect()
}

/// The header's buttons for a state's actions. Start takes Stop's place,
/// ink-filled, when nothing runs; a failed start can leave services
/// running, so Stop stays beside Start when the state offers both.
fn header_actions(offered: &[Action]) -> Vec<(Action, Glyph, &'static str)> {
    let mut buttons = vec![
        (Action::Open, Glyph::ExternalLink, "open"),
        (Action::Restart, Glyph::Restart, "restart"),
    ];
    let start = offered.contains(&Action::Start);
    if start {
        buttons.push((Action::Start, Glyph::Play, "start"));
    }
    if offered.contains(&Action::Stop) || !start {
        buttons.push((Action::Stop, Glyph::Stop, "stop"));
    }
    buttons
}

/// How fast an identity-row part gives up room when the row is too narrow:
/// after the URL (which only takes leftover room), the state label goes
/// first and the name and instance last.
const SHRINK_FIRST: f32 = 6.;

fn shrink_first<E: Styled>(mut element: E) -> E {
    element.style().flex_shrink = Some(SHRINK_FIRST);
    element
}

fn header_button(
    id: &'static str,
    glyph: Glyph,
    label: &'static str,
    enabled: bool,
    filled: bool,
    ui: &Ui,
) -> Stateful<Div> {
    let button = if filled && enabled {
        primary_button(id, glyph, label, ui)
    } else {
        action_button(id, glyph, label, enabled, ui)
    };
    button
        .w(px(ACTION_W))
        .h(px(ACTION_H))
        .flex_none()
        .justify_center()
}

fn menu_row(id: impl Into<gpui_kit::ElementId>, ui: &Ui) -> Stateful<Div> {
    let p = ui.p;
    div()
        .id(id)
        .h(px(28.))
        .px(space::S4)
        .flex()
        .items_center()
        .gap(space::S4)
        .rounded(px(2.))
        .type_step(text::BODY)
        .text_color(p.text_primary)
        .cursor_pointer()
        .hover(move |d| d.bg(p.surface_1))
}

fn menu_panel(ui: &Ui) -> Div {
    let p = ui.p;
    div()
        .flex()
        .flex_col()
        .p(space::S2)
        .rounded(radius::CONTROL)
        .bg(if matches!(p.mode, hack_desktop_ui::tokens::Mode::Light) {
            p.surface
        } else {
            p.surface_1
        })
        .hairline(p.border)
}

impl HackApp {
    /// The 48 px identity row.
    pub(crate) fn project_identity(
        &self,
        list: &ListView,
        d: &DetailView,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = ui.p;
        let project = list
            .running
            .iter()
            .chain(&list.stopped)
            .find(|row| row.key.project == d.name);
        let status = Status::of(&d.state);
        let busy = d.busy || self.machine.busy();
        let restarting = d.busy && self.action_progress.contains_key(&d.key);
        let mut actions = div().flex_none().flex().items_center().gap(space::S4);
        for (a, glyph, id) in header_actions(&d.actions) {
            let enabled = !busy && d.actions.contains(&a);
            let button = header_button(id, glyph, a.label(), enabled, a == Action::Start, ui);
            actions = actions.child(if enabled {
                button
                    .on_click(cx.listener(move |this, _, _, cx| this.run_action(a, cx)))
                    .test_support()
                    .into_any_element()
            } else {
                button.test_support().into_any_element()
            });
        }
        actions = actions.child(self.header_more_menu(d, project, ui, cx));
        let url = d.url.clone().map(|u| {
            let copied = self.copied.is_some();
            let to_copy = u.clone();
            // The URL takes what is left (Open reaches it too).
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(space::S2)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(ui.mono.clone())
                        .type_step(text::MONO)
                        .text_color(p.text_secondary)
                        .child(u),
                )
                .child(
                    icon_button(
                        "copy-url",
                        if copied { Glyph::Check } else { Glyph::Copy },
                        ui,
                    )
                    .flex_none()
                    .tooltip(move |window, cx| {
                        Tooltip::new(if copied { "Copied" } else { "Copy URL" }).build(window, cx)
                    })
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.copy_url(to_copy.clone(), cx)),
                    ),
                )
        });
        div()
            .id("project-identity")
            .h(px(IDENTITY_ROW))
            .flex_none()
            .flex()
            .items_center()
            .gap(space::S6)
            .px(space::S7)
            // Name, instance and state shrink and truncate before the
            // lifecycle actions, which always stay in reach.
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(space::S2)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .type_step(text::HEADLINE)
                            .text_color(p.text_primary)
                            .child(d.name.clone()),
                    )
                    .when(d.always_on, |row| {
                        row.child(
                            div()
                                .id("always-on-pin")
                                .child(icon(Glyph::Pin, size_icon(), p.text_secondary))
                                .tooltip(|window, cx| Tooltip::new("Always on").build(window, cx)),
                        )
                    }),
            )
            .children(project.map(|row| self.instance_switcher(row, d, ui, cx)))
            .child(
                shrink_first(div())
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(space::S4)
                    .type_step(text::BODY)
                    .text_color(p.text_secondary)
                    // Busy is a ring, never a coloured dot.
                    .child(if status == Status::Busy {
                        div()
                            .size(hack_desktop_ui::tokens::size::DOT)
                            .flex_none()
                            .rounded_full()
                            .border(px(1.5))
                            .border_color(p.states.stopped.dot)
                    } else {
                        dot(status, ui)
                    })
                    .child(div().min_w_0().truncate().child(state_label(d, restarting))),
            )
            .children(url)
            .when(d.url.is_none(), |row| row.child(div().flex_1()))
            .child(actions)
            .test_support()
    }

    fn instance_switcher(
        &self,
        row: &Row,
        d: &DetailView,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui.p;
        let entries = instances(row);
        let (name, glyph) = entries
            .iter()
            .find(|(key, ..)| *key == d.key)
            .map_or(("main".to_owned(), Glyph::Branch), |(_, name, glyph, _)| {
                (name.clone(), *glyph)
            });
        let trigger = div()
            .id("instance-switcher")
            .h(px(28.))
            .min_w_0()
            .flex()
            .items_center()
            .gap(space::S2)
            .px(space::S4)
            .rounded(radius::CONTROL)
            .hairline(p.border)
            .cursor_pointer()
            .hover(move |d| d.bg(p.surface_1))
            .type_step(text::BODY)
            .text_color(p.text_primary)
            .child(icon(glyph, size_icon(), p.text_secondary).flex_none())
            .child(div().min_w_0().max_w(px(180.)).truncate().child(name))
            .child(icon(Glyph::ChevronDown, px(12.), p.text_secondary).flex_none())
            .test_support()
            .into_any_element();
        let app = cx.entity().downgrade();
        let ui = ui.clone();
        let current = d.key.clone();
        Popover::new("instance-menu")
            .min_w_0()
            .anchor(gpui_kit::Anchor::TopLeft)
            .trigger_with(move |_, _, _| trigger)
            .content(move |_, _, cx| {
                let popover = cx.entity().downgrade();
                let p = ui.p;
                let mut menu = menu_panel(&ui).w(px(320.));
                for (i, (key, name, glyph, path)) in entries.iter().enumerate() {
                    let app = app.clone();
                    let popover = popover.clone();
                    let key = key.clone();
                    let selected = key == current;
                    menu = menu.child(
                        menu_row(("instance-entry", i), &ui)
                            .when(selected, |row| row.bg(p.selection))
                            .child(icon(*glyph, size_icon(), p.text_secondary))
                            .child(div().flex_none().child(name.clone()))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(ui.mono.clone())
                                    .type_step(text::MONO)
                                    .text_color(p.text_muted)
                                    .child(
                                        path.as_deref()
                                            .map(crate::sidebar_view::short_path)
                                            .unwrap_or_default(),
                                    ),
                            )
                            .on_click(move |_, window, cx| {
                                let _ =
                                    popover.update(cx, |popover, cx| popover.dismiss(window, cx));
                                let _ = app.update(cx, |app, cx| {
                                    app.select_instance(key.clone(), cx);
                                    app.sidebar_open.reveal(&key);
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn header_more_menu(
        &self,
        d: &DetailView,
        project: Option<&Row>,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui.p;
        let trigger = icon_button("header-more", Glyph::More, ui)
            .size(px(28.))
            .flex_none()
            .hairline(p.border)
            .rounded(radius::CONTROL)
            .tooltip(|window, cx| Tooltip::new("More").build(window, cx))
            .test_support()
            .into_any_element();
        let root = project
            .and_then(|row| {
                row.branches
                    .iter()
                    .find(|b| b.key == d.key)
                    .and_then(|b| b.checkout.clone())
                    .or_else(|| row.root.clone().filter(|_| d.branch.is_none()))
            })
            .map(std::path::PathBuf::from);
        let always_on = d.always_on;
        let ui = ui.clone();
        let app = cx.entity().downgrade();
        Popover::new("header-more-menu")
            .anchor(gpui_kit::Anchor::TopRight)
            .trigger_with(move |_, _, _| trigger)
            .content(move |_, _, cx| {
                let popover = cx.entity().downgrade();
                let p = ui.p;
                let mut menu = menu_panel(&ui).w(px(240.)).child(
                    div()
                        .h(px(32.))
                        .px(space::S4)
                        .flex()
                        .items_center()
                        .justify_between()
                        .type_step(text::BODY)
                        .text_color(p.text_primary)
                        .child("Always on")
                        .child(always_on_switch(
                            always_on,
                            Some(crate::view::ALWAYS_ON_REASON),
                            &ui,
                        )),
                );
                if let Some(root) = root.clone() {
                    let copy = root.to_string_lossy().into_owned();
                    let dismiss = popover.clone();
                    menu = menu.child(
                        menu_row("header-copy-path", &ui)
                            .child(icon(Glyph::Copy, size_icon(), p.text_secondary))
                            .child("Copy path")
                            .on_click(move |_, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                                let _ =
                                    dismiss.update(cx, |popover, cx| popover.dismiss(window, cx));
                            }),
                    );
                    #[cfg(hack_terminal)]
                    {
                        let dismiss = popover.clone();
                        let app = app.clone();
                        menu = menu.child(
                            menu_row("header-open-terminal", &ui)
                                .child(icon(Glyph::Terminal, size_icon(), p.text_secondary))
                                .child("Open in terminal")
                                .on_click(move |_, window, cx| {
                                    let _ = dismiss
                                        .update(cx, |popover, cx| popover.dismiss(window, cx));
                                    let _ = app.update(cx, |app, cx| {
                                        if let Some(detail) = app.model.detail() {
                                            app.ensure_panel(window, cx);
                                            app.open_tab(
                                                &detail,
                                                crate::terminal::NewTab::Host,
                                                window,
                                                cx,
                                            );
                                        }
                                    });
                                }),
                        );
                    }
                    let dismiss = popover.clone();
                    menu = menu.child(
                        menu_row("header-reveal", &ui)
                            .child(icon(Glyph::Folder, size_icon(), p.text_secondary))
                            .child(if cfg!(target_os = "macos") {
                                "Show in Finder"
                            } else {
                                "Show in file manager"
                            })
                            .on_click(move |_, window, cx| {
                                cx.reveal_path(&root);
                                let _ =
                                    dismiss.update(cx, |popover, cx| popover.dismiss(window, cx));
                            }),
                    );
                }
                let _ = &app;
                menu
            })
            .into_any_element()
    }

    /// The 36 px tab row: Services, Instances │ Env, Config, then the key
    /// hint and the Files toggle.
    pub(crate) fn project_tabs(
        &self,
        list: &ListView,
        d: &DetailView,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = ui.p;
        let active = tab_of(self.tab);
        let instances = list
            .running
            .iter()
            .chain(&list.stopped)
            .find(|row| row.key.project == d.name)
            .map_or(0, |row| 1 + row.branches.len());
        let uncommitted = self.uncommitted_count();
        // A worktree without an instance is only reachable from Config's
        // own checkout picker.
        let checkout_picker = (active == crate::config_view::TAB
            && list
                .running
                .iter()
                .chain(&list.stopped)
                .find(|row| row.key.project == d.name)
                .is_some_and(|row| !row.unaddressed_worktrees.is_empty()))
        .then(|| {
            shrink_first(div())
                .min_w_0()
                .overflow_hidden()
                .flex()
                .items_center()
                .child(self.config_checkout_picker(cx))
        });
        let mut row = div()
            .id("project-tabs")
            .h(px(TAB_ROW))
            .flex_none()
            .flex()
            .items_stretch()
            .gap(space::S8)
            .px(space::S7)
            .hairline_b(p.border);
        for (i, (index, label)) in tabs().into_iter().enumerate() {
            if i == 2 {
                row = row.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .child(div().w(px(1.)).h(px(16.)).bg(p.border)),
                );
            }
            let selected = active == index;
            let mut tab = div()
                .id(("project-tab", index))
                .flex_none()
                .flex()
                .items_center()
                .gap(space::S2)
                .border_b_2()
                .border_color(if selected {
                    p.text_primary
                } else {
                    gpui_kit::transparent_black()
                })
                .type_step(if selected {
                    text::BODY_STRONG
                } else {
                    text::BODY
                })
                .font_weight(if selected {
                    gpui_kit::FontWeight::SEMIBOLD
                } else {
                    gpui_kit::FontWeight::NORMAL
                })
                .text_color(if selected {
                    p.text_primary
                } else {
                    p.text_muted
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| this.set_tab(index, cx)))
                .child(label);
            if index == crate::copies_view::COPIES_TAB && instances > 0 {
                tab = tab.child(instances.to_string());
            }
            if index == crate::config_view::TAB && uncommitted > 0 {
                let tip = if uncommitted == 1 {
                    "1 Hack file not committed".to_owned()
                } else {
                    format!("{uncommitted} Hack files not committed")
                };
                tab = tab.child(
                    div()
                        .id("config-uncommitted")
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(space::S1)
                        .px(space::S2)
                        .h(px(18.))
                        .rounded(radius::CONTROL)
                        .hairline(p.border)
                        .type_step(text::SMALL)
                        .text_color(p.text_secondary)
                        .child(icon(Glyph::Branch, px(12.), p.text_secondary))
                        .child(uncommitted.to_string())
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        // The list lives in Config › Not committed.
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.show_not_committed(cx);
                        })),
                );
            }
            row = row.child(tab.test_support());
        }
        let open = self.files_panel_open;
        row.child(div().flex_1())
            .children(checkout_picker)
            // The hint gives way first, so the Files toggle stays in reach.
            .child(
                shrink_first(div())
                    .min_w_0()
                    .flex()
                    .items_center()
                    .font_family(ui.mono.clone())
                    .type_step(text::SMALL)
                    .text_color(p.text_muted)
                    .child(div().min_w_0().truncate().child(key_hint())),
            )
            .child(
                div().flex_none().flex().items_center().child(
                    div()
                        .id("files-toggle")
                        .size(px(28.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(radius::CONTROL)
                        .cursor_pointer()
                        .when(open, |b| b.bg(p.selection))
                        .when(!open, move |b| b.hover(move |b| b.bg(p.surface_1)))
                        .child(icon(
                            Glyph::Sidebar,
                            size_icon(),
                            if open {
                                p.text_primary
                            } else {
                                p.text_secondary
                            },
                        ))
                        .tooltip(|window, cx| Tooltip::new("Files").build(window, cx))
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_files_panel(cx)))
                        .test_support(),
                ),
            )
    }

    /// The one optional notice line under the tabs.
    pub(crate) fn project_notice(
        &self,
        list: &ListView,
        d: &DetailView,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let p = ui.p;
        // A daemon banner already explains an unobserved project.
        let daemon_banner = list.banners.iter().any(|b| {
            matches!(
                b,
                hack_desktop_core::viewmodel::Banner::DaemonOff
                    | hack_desktop_core::viewmodel::Banner::DaemonMismatch { .. }
            )
        });
        let reason = match &d.state {
            ProjectState::NeedsAttention { reason } => Some(reason.as_str()),
            ProjectState::Unknown { reason } if !daemon_banner => Some(reason.as_str()),
            _ => None,
        };
        let slow = self.slow_action_warning(&d.key);
        let found = notice(&NoticeInput {
            last_error: d.last_error.as_deref(),
            state: &d.state,
            reason,
            progress: self.action_progress.get(&d.key).map(String::as_str),
            slow: slow.as_deref(),
            always_on: d
                .always_on_note
                .as_ref()
                .map(|(tone, note)| (*tone, note.as_str())),
            busy: d.busy,
            doctor_findings: self.doctor.findings_for(&d.name),
        })?;
        let doctor_n = self.doctor.findings_for(&d.name);
        let show_logs = notice_link("notice-show-logs", "Show logs", ui)
            .on_click(cx.listener(|this, _, window, cx| this.show_logs_surface(window, cx)))
            .into_any_element();
        let project = d.name.clone();
        let open_doctor = notice_link("notice-open-doctor", "Open Doctor", ui)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_doctor(Some(project.clone()), cx);
            }))
            .into_any_element();
        let (glyph, text_line, links): (Option<(Glyph, gpui_kit::Hsla)>, String, Vec<AnyElement>) =
            match found {
                Notice::Failed(text) => {
                    let mut links = vec![show_logs];
                    if let Some(error) = d.last_error.clone() {
                        links.push(
                            notice_link("notice-copy-error", "Copy error", ui)
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(error.clone()));
                                })
                                .into_any_element(),
                        );
                    }
                    (Some((Glyph::CircleAlert, p.states.failed.fg)), text, links)
                }
                Notice::Degraded(text) => {
                    let mut links = vec![show_logs];
                    if doctor_n > 0 {
                        links.push(open_doctor);
                    }
                    (Some((Glyph::Alert, p.states.degraded.fg)), text, links)
                }
                Notice::Busy(text) => (None, text, vec![]),
                Notice::Info(text) => (Some((Glyph::Info, p.text_secondary)), text, vec![]),
                Notice::Doctor(n) => (
                    Some((Glyph::Stethoscope, p.text_secondary)),
                    if n == 1 {
                        "Doctor found 1 issue for this project.".into()
                    } else {
                        format!("Doctor found {n} issues for this project.")
                    },
                    vec![open_doctor],
                ),
            };
        Some(
            div()
                .id("project-notice")
                .h(px(NOTICE_ROW))
                .flex_none()
                .flex()
                .items_center()
                .gap(space::S4)
                .px(space::S7)
                .hairline_b(p.border)
                .type_step(text::BODY)
                .text_color(p.text_primary)
                .children(glyph.map(|(glyph, color)| glyph_icon(glyph, size_icon(), color)))
                .child(div().flex_1().min_w_0().truncate().child(text_line))
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(space::S7)
                        .children(links),
                )
                .test_support()
                .into_any_element(),
        )
    }

    /// Hack files with uncommitted changes in the selected checkout.
    pub(crate) fn uncommitted_count(&self) -> usize {
        self.changes_count()
    }

    /// Cmd-B: the Files panel, or with a service selected (where the panel
    /// is not shown) the service's own Files view.
    pub(crate) fn show_files_surface(
        &mut self,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_service().is_some() {
            self.set_service_tab(crate::service_view::ServiceTab::Files, window, cx);
        } else {
            self.toggle_files_panel(cx);
        }
    }

    pub(crate) fn toggle_files_panel(&mut self, cx: &mut Context<Self>) {
        self.files_panel_open = !self.files_panel_open;
        if self.files_panel_open {
            // Opening the panel reads the checkout again.
            self.reread_files_tree();
        }
        cx.notify();
    }

    /// Cmd-L: the logs drawer, the one log surface.
    pub(crate) fn show_logs_surface(
        &mut self,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) {
        // With a service selected, its own Logs view: the drawer is not
        // shown on the service route.
        if self.selected_service().is_some() {
            self.set_service_tab(crate::service_view::ServiceTab::Logs, window, cx);
            return;
        }
        #[cfg(hack_terminal)]
        self.show_instance_terminal_logs(window, cx);
        #[cfg(not(hack_terminal))]
        {
            let _ = window;
            self.set_tab(1, cx);
        }
    }
}

/// A text link on the notice line (ink, underlined).
fn notice_link(id: &'static str, label: &'static str, ui: &Ui) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .type_step(text::BODY)
        .text_color(ui.p.text_primary)
        .underline()
        .cursor_pointer()
        .child(label)
}

fn size_icon() -> gpui_kit::Pixels {
    hack_desktop_ui::tokens::size::ICON
}

#[cfg(test)]
mod tests {
    use super::*;
    use hack_desktop_core::state::ServiceView;

    fn svc(name: &str, running: bool) -> ServiceView {
        ServiceView {
            name: name.into(),
            running,
            status: String::new(),
            exit_code: None,
            completed: false,
            created: true,
            route: None,
            compose_container: true,
            intentionally_stopped: false,
            native_startup: None,
        }
    }

    fn input(state: &ProjectState) -> NoticeInput<'_> {
        NoticeInput {
            last_error: None,
            state,
            reason: None,
            progress: None,
            slow: None,
            always_on: None,
            busy: false,
            doctor_findings: 0,
        }
    }

    #[test]
    fn tabs_are_four_views_and_sub_views_sit_under_their_tab() {
        let labels: Vec<_> = tabs().iter().map(|(_, l)| *l).collect();
        assert_eq!(labels, ["Services", "Instances", "Env", "Config"]);
        assert_eq!(tab_of(TAB_CATALOG), TAB_SERVICES);
        assert_eq!(tab_of(TAB_CHANGES), crate::config_view::TAB);
        assert_eq!(IDENTITY_ROW + TAB_ROW, 84.);
    }

    #[test]
    fn the_notice_shows_the_worst_thing_only() {
        let degraded = ProjectState::Degraded {
            down: vec!["proxy".into(), "worker".into()],
        };
        let mut i = input(&degraded);
        i.doctor_findings = 2;
        i.busy = true;
        i.progress = Some("Restarting api");
        assert_eq!(
            notice(&i),
            Some(Notice::Degraded(
                "proxy and worker are down. Doctor found 2 issues for this project.".into()
            ))
        );
        i.last_error = Some("api exited with code 1: port 3000 is already in use.\nmore");
        assert_eq!(
            notice(&i),
            Some(Notice::Failed(
                "api exited with code 1: port 3000 is already in use.".into()
            ))
        );
        let running = ProjectState::Running {
            uptime: None,
            exited_ok: vec![],
        };
        let mut busy = input(&running);
        busy.busy = true;
        busy.progress = Some("Restarting api, web and worker · 12 s");
        assert_eq!(
            notice(&busy),
            Some(Notice::Busy("Restarting api, web and worker · 12 s".into()))
        );
        busy.busy = false;
        busy.doctor_findings = 1;
        assert_eq!(notice(&busy), Some(Notice::Doctor(1)));
        busy.doctor_findings = 0;
        assert_eq!(notice(&busy), None);
        // An unreadable state keeps its reason on the notice line.
        let unknown = ProjectState::Unknown {
            reason: "Runtime busy; try again shortly".into(),
        };
        let mut u = input(&unknown);
        assert_eq!(
            notice(&u),
            None,
            "no reason given (a daemon banner explains it)"
        );
        u.reason = Some("Runtime busy; try again shortly");
        assert_eq!(
            notice(&u),
            Some(Notice::Info("Runtime busy; try again shortly".into()))
        );
        // A branch instance's always-on trouble shows only through its note.
        let running = ProjectState::Running {
            uptime: None,
            exited_ok: vec![],
        };
        let mut a = input(&running);
        a.always_on = Some((
            hack_desktop_core::machine::Tone::Attention,
            "Always-on stopped trying after 3 failures",
        ));
        assert_eq!(
            notice(&a),
            Some(Notice::Degraded(
                "Always-on stopped trying after 3 failures".into()
            ))
        );
        a.always_on = Some((hack_desktop_core::machine::Tone::Ok, "Always on"));
        a.doctor_findings = 1;
        assert_eq!(
            notice(&a),
            Some(Notice::Doctor(1)),
            "plain always-on is not news"
        );
    }

    // A headless app needs GPUI's test support (the `screenshots` feature).
    #[cfg(feature = "screenshots")]
    #[test]
    fn a_focused_service_keeps_its_own_number_keys() {
        use gpui_kit::{Action as _, KeyContext, Keystroke};
        let mut cx = gpui_kit::HeadlessAppContext::with_platform(
            std::sync::Arc::new(gpui_kit::NoopTextSystem::new()),
            std::sync::Arc::new(hack_desktop_ui::icons::Assets),
            || Ok(None),
        );
        cx.update(crate::view::bind_keys);
        let keymap = cx.update(|cx| cx.key_bindings());
        let key = Keystroke::parse(crate::service_view::SERVICE_TAB_KEYS[0]).expect("key");
        let window = KeyContext::parse("HackWindow").expect("context");
        let service = KeyContext::parse("ServiceDetails").expect("context");
        let action = |stack: &[KeyContext]| {
            let keymap = keymap.borrow();
            let (found, _) = keymap.bindings_for_input(std::slice::from_ref(&key), stack);
            found.first().map(|b| b.action().name())
        };
        assert_eq!(
            action(std::slice::from_ref(&window)),
            Some(ShowServices.name()),
            "the project's first tab outside a service"
        );
        assert_eq!(
            action(&[window, service]),
            Some(crate::service_view::ServiceInfo.name()),
            "a focused service keeps its Info key"
        );
    }

    // A headless app needs GPUI's test support (the `screenshots` feature).
    #[cfg(feature = "screenshots")]
    #[test]
    fn the_actions_stay_in_reach_at_the_narrowest_window() {
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext as _, WindowOptions, px};
        use hack_desktop_core::fixtures::{self, Fixture};
        use hack_desktop_core::source::FixtureSource;
        let mut cx = gpui_kit::HeadlessAppContext::with_platform(
            std::sync::Arc::new(gpui_kit::NoopTextSystem::new()),
            std::sync::Arc::new(hack_desktop_ui::icons::Assets),
            || Ok(None),
        );
        cx.update(gpui_kit::init);
        // The window's minimum width.
        let options = WindowOptions {
            focus: false,
            show: false,
            window_bounds: Some(gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::new(
                gpui_kit::point(px(0.), px(0.)),
                gpui_kit::size(px(760.), px(600.)),
            ))),
            ..WindowOptions::default()
        };
        let (window, _) = cx
            .update(|cx| {
                gpui_kit::open_window(options, cx, |window, cx| {
                    cx.new(|cx| {
                        let mut app = crate::view::HackApp::new(
                            std::sync::Arc::new(FixtureSource(Fixture::FailedStart)),
                            false,
                            window,
                            cx,
                        );
                        app.select(fixtures::selected(Fixture::FailedStart));
                        app
                    })
                })
            })
            .expect("open a headless window");
        let (more, files, width) = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                (
                    window.find("header-more".to_owned()).bounds(),
                    window.find("files-toggle".to_owned()).bounds(),
                    window.viewport_size().width,
                )
            })
            .unwrap();
        assert!(more.right() <= width, "{more:?} past {width:?}");
        assert!(files.right() <= width, "{files:?} past {width:?}");
    }

    // A headless app needs GPUI's test support (the `screenshots` feature).
    #[cfg(feature = "screenshots")]
    #[test]
    fn the_logs_and_files_keys_on_a_service_show_its_views() {
        use gpui_kit::{AppContext as _, WindowOptions};
        use hack_desktop_core::fixtures::{self, Fixture};
        use hack_desktop_core::source::FixtureSource;
        let mut cx = gpui_kit::HeadlessAppContext::with_platform(
            std::sync::Arc::new(gpui_kit::NoopTextSystem::new()),
            std::sync::Arc::new(hack_desktop_ui::icons::Assets),
            || Ok(None),
        );
        cx.update(gpui_kit::init);
        let options = WindowOptions {
            focus: false,
            show: false,
            ..WindowOptions::default()
        };
        let (window, app) = cx
            .update(|cx| {
                gpui_kit::open_window(options, cx, |window, cx| {
                    cx.new(|cx| {
                        let mut app = crate::view::HackApp::new(
                            std::sync::Arc::new(FixtureSource(Fixture::Running)),
                            false,
                            window,
                            cx,
                        );
                        app.select(fixtures::selected(Fixture::Running));
                        app
                    })
                })
            })
            .expect("open a headless window");
        cx.update_window(window, |_, window, cx| {
            app.update(cx, |a, cx| {
                let key = a.model.selected_key().expect("selected");
                a.select_service(key, "api".into(), window, cx);
                a.show_logs_surface(window, cx);
            });
        })
        .unwrap();
        let tab = cx.update(|cx| app.read(cx).service_pane.tab);
        assert_eq!(tab, crate::service_view::ServiceTab::Logs);
        // The files key likewise opens the service's Files view, and leaves
        // the project's panel alone.
        cx.update_window(window, |_, window, cx| {
            app.update(cx, |a, cx| a.show_files_surface(window, cx));
        })
        .unwrap();
        let (tab, panel) = cx.update(|cx| {
            let a = app.read(cx);
            (a.service_pane.tab, a.files_panel_open)
        });
        assert_eq!(tab, crate::service_view::ServiceTab::Files);
        assert!(!panel);
    }

    #[test]
    fn a_failed_start_keeps_stop_beside_start() {
        let ids = |state: &ProjectState| -> Vec<&str> {
            header_actions(state.actions())
                .iter()
                .map(|(_, _, id)| *id)
                .collect()
        };
        let failed = ProjectState::FailedStart {
            services: vec!["api".into()],
        };
        assert_eq!(ids(&failed), ["open", "restart", "start", "stop"]);
        assert_eq!(ids(&ProjectState::Stopped), ["open", "restart", "start"]);
        let running = ProjectState::Running {
            uptime: None,
            exited_ok: vec![],
        };
        assert_eq!(ids(&running), ["open", "restart", "stop"]);
    }

    #[test]
    fn the_state_reads_as_the_design_says() {
        use hack_desktop_core::fixtures::{self, Fixture};
        use hack_desktop_core::viewmodel::{AppModel, Event};
        let mut model = AppModel::new();
        let t = model.begin_refresh();
        assert!(model.finish_refresh(t, fixtures::snapshot(Fixture::Running)));
        model.apply(Event::Select("storefront".into()));
        let mut d = model.detail().expect("fixture detail");
        d.services = vec![svc("api", true), svc("web", true), svc("worker", false)];
        d.state = ProjectState::Running {
            uptime: None,
            exited_ok: vec![],
        };
        assert_eq!(state_label(&d, false), "Running · 2 of 3");
        assert_eq!(state_label(&d, true), "Restarting · 2 of 3 running");
        d.state = ProjectState::Starting;
        assert_eq!(state_label(&d, true), "Starting · 2 of 3 running");
        d.state = ProjectState::Warming;
        assert_eq!(state_label(&d, true), "Warming…");
        assert_eq!(state_label(&d, false), "Warming…");
        d.state = ProjectState::Degraded {
            down: vec!["worker".into()],
        };
        assert_eq!(state_label(&d, false), "Degraded · 1 of 3 down");
        d.state = ProjectState::FailedStart {
            services: vec!["api".into()],
        };
        assert_eq!(state_label(&d, false), "Failed to start · api");
        d.state = ProjectState::Stopped;
        assert_eq!(state_label(&d, false), "Stopped");
    }
}
