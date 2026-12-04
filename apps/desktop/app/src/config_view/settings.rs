//! Config › Settings: the options the project sets, each with its control,
//! and Add option for the rest. Every change is a patch on the shared draft.
//! Machine › Global config uses the same form with the global catalog.

use std::collections::HashMap;

use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::Button,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
};
use gpui_kit::{
    AnyElement, Context, Entity, Focusable as _, IntoElement, ParentElement as _, SharedString,
    Styled as _, Subscription, Task, Window, div, prelude::*, px,
};
use hack_desktop_core::config_edit::{
    Op,
    json::Node,
    settings::{self, Control, Field, Group, Row, Shown},
    validate::{DocKind, Severity},
};
use hack_desktop_ui::{
    components::{StyledExt as _, Ui, action_button, icon},
    icons::Glyph,
    tokens::{space, text},
};

use super::{Mode, mono, muted, strong, text_link};
use crate::view::HackApp;

const CONTROL_W: gpui_kit::Pixels = px(320.);
const FIELD_H: gpui_kit::Pixels = px(32.);
const POPOVER_W: gpui_kit::Pixels = px(360.);

/// The input behind a text or number row.
pub(super) struct SettingInput {
    state: Entity<InputState>,
    /// The value it shows, to tell an outside change from typing.
    shown: String,
    /// Text the draft can't take (not a whole number); Save waits while it
    /// is there, and leaving the field drops it.
    pub(super) invalid: Option<&'static str>,
    _subs: Vec<Subscription>,
}

/// The Add option popover.
pub(super) struct AddOption {
    search: Entity<InputState>,
    _sub: Subscription,
}

impl AddOption {
    /// Fixtures type into the search.
    #[cfg(feature = "screenshots")]
    pub(super) fn search(&self) -> Entity<InputState> {
        self.search.clone()
    }
}

/// What the project's global config says for `sessions.mux`, for the
/// "Overrides global" line.
#[derive(Default)]
pub(super) enum GlobalMux {
    #[default]
    Unread,
    Reading(#[allow(dead_code)] Task<()>),
    Read(Option<String>),
}

impl HackApp {
    fn settings_tree(&self) -> Option<(Node, DocKind)> {
        let root = self.config.buffer()?.tree()?.ok()?;
        let kind = DocKind::detect(&root);
        Some((root, kind))
    }

    fn apply_settings(&mut self, ops: Vec<Op>, cx: &mut Context<Self>) {
        self.edit_config(cx, |buffer| {
            let _ = buffer.edit_all(ops);
        });
    }

    /// Create or refresh the inputs of the text and number rows. A field the
    /// user is typing in keeps what they typed; the others follow the draft.
    fn setting_inputs(&mut self, rows: &[Row], window: &mut Window, cx: &mut Context<Self>) {
        let mut keep = Vec::new();
        for row in rows {
            let Row::Field { field, shown } = row else {
                continue;
            };
            let (Control::Text | Control::Number { .. }, Shown::Text(value)) =
                (field.control, shown)
            else {
                continue;
            };
            keep.push(field.key);
            if let Some(input) = self.config.setting_inputs.get_mut(field.key) {
                if input.shown != *value {
                    let focused = input.state.read(cx).focus_handle(cx).is_focused(window);
                    if !focused {
                        let state = input.state.clone();
                        let value = value.clone();
                        state.update(cx, |state, cx| state.set_value(value, window, cx));
                        input.shown.clone_from(&input_value(&input.state, cx));
                        input.invalid = None;
                    }
                }
                continue;
            }
            let key = field.key;
            let value = value.clone();
            let state = cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder(field.default);
                state.set_value(value.clone(), window, cx);
                state
            });
            let sub = cx.subscribe_in(
                &state,
                window,
                move |app, state, event: &InputEvent, window, cx| {
                    let Some(field) = settings::field_in(app.config.scope(), key) else {
                        return;
                    };
                    match event {
                        InputEvent::Change => {
                            let text = state.read(cx).value().to_string();
                            match settings::set_text(field, &text) {
                                Some(op) => {
                                    if let Some(input) = app.config.setting_inputs.get_mut(key) {
                                        input.invalid = None;
                                        input.shown.clone_from(&text);
                                    }
                                    app.apply_settings(vec![op], cx);
                                }
                                None => {
                                    // Not a whole number: the draft keeps its value.
                                    if let Some(input) = app.config.setting_inputs.get_mut(key) {
                                        input.invalid = settings::problem(field, &text);
                                    }
                                    cx.notify();
                                }
                            }
                        }
                        InputEvent::Blur => {
                            // Leaving the field shows what the draft holds.
                            let current = app.settings_tree().and_then(|(root, _)| {
                                match settings::read(&root, field) {
                                    Some(Shown::Text(value)) => Some(value),
                                    _ => None,
                                }
                            });
                            if let Some(value) = current
                                && state.read(cx).value().as_ref() != value.as_str()
                            {
                                state.update(cx, |state, cx| {
                                    state.set_value(value.clone(), window, cx)
                                });
                            }
                            if let Some(input) = app.config.setting_inputs.get_mut(key) {
                                input.invalid = None;
                                input.shown = input_value(&input.state, cx);
                            }
                            cx.notify();
                        }
                        _ => {}
                    }
                },
            );
            self.config.setting_inputs.insert(
                key,
                SettingInput {
                    state,
                    shown: value,
                    invalid: None,
                    _subs: vec![sub],
                },
            );
        }
        self.config
            .setting_inputs
            .retain(|key, _| keep.contains(key));
        if let Some(key) = self.config.focus_option.take() {
            // A switch or select has nothing to type into.
            if let Some(input) = self.config.setting_inputs.get(key) {
                input.state.update(cx, |state, cx| state.focus(window, cx));
            }
        }
    }

    /// Read the global `sessions.mux` once per pane, for the override line.
    fn read_global_mux(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.config.global_mux, GlobalMux::Unread) || !self.live {
            return;
        }
        let Some(field) = hack_desktop_core::config_form::GLOBAL
            .iter()
            .copied()
            .find(|field| field.key == "sessions.mux")
        else {
            return;
        };
        let source = self.source.pinned().unwrap_or_else(|| self.source.clone());
        self.config.global_mux = GlobalMux::Reading(cx.spawn(async move |this, cx| {
            let report = cx
                .background_executor()
                .spawn(async move { source.config_read(None, field) })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.config.global_mux =
                    GlobalMux::Read(report.ok().and_then(|report| report.current));
                cx.notify();
            });
        }));
    }

    pub(super) fn config_settings(
        &mut self,
        ui: &Ui,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((root, kind)) = self.settings_tree() else {
            return div().into_any_element();
        };
        let global = self.config.global;
        let rows = if global {
            settings::global_rows(&root)
        } else {
            settings::rows(&root, kind)
        };
        if !global
            && rows
                .iter()
                .any(|row| matches!(row, Row::Field { field, .. } if field.key == "sessions.mux"))
        {
            self.read_global_mux(cx);
        }
        self.setting_inputs(&rows, window, cx);
        let read_only = self
            .config
            .buffer()
            .is_some_and(|buffer| buffer.read_only());
        let issues = self.config.all_issues();
        let header = div()
            .relative()
            .flex()
            .items_center()
            .gap(space::S4)
            .pb(space::S4)
            .when(!global, |row| {
                row.child(
                    div()
                        .type_step(text::HEADLINE)
                        .text_color(ui.p.text_primary)
                        .child("Settings"),
                )
            })
            .child(muted(
                "Only options you set are listed. Defaults apply to the rest.",
                ui,
            ))
            .child(div().flex_1())
            .when(!read_only, |row| {
                row.child(
                    action_button("config-add-option", Glyph::Plus, "Add option", true, ui)
                        .on_click(cx.listener(|app, _, window, cx| {
                            app.toggle_add_option(window, cx);
                        })),
                )
            })
            .children(self.add_option_popover(&root, ui, cx));
        // Each group is a direct child of the scroll container, so a picked
        // option's group can be scrolled into view.
        // Asked for two renders: the first lays the new row out, the
        // second can scroll to it.
        let scroll_to = match self.config.scroll_option.take() {
            Some((key, left)) => {
                if left > 1 {
                    self.config.scroll_option = Some((key, left - 1));
                }
                Some(key)
            }
            None => None,
        };
        let mut target = None;
        let mut children = 1;
        let mut body = div().flex().flex_col().gap(space::S7).child(header);
        if rows.is_empty() {
            body = body.child(muted("This file sets no options yet.", ui));
        }
        for &group in Group::of(self.config.scope()) {
            let in_group: Vec<&Row> = rows
                .iter()
                .filter(|row| matches!(row, Row::Field { field, .. } if field.group == group))
                .collect();
            if in_group.is_empty() {
                continue;
            }
            if in_group
                .iter()
                .any(|row| matches!(row, Row::Field { field, .. } if Some(field.key) == scroll_to))
            {
                target = Some(children);
            }
            children += 1;
            let mut list = div().flex().flex_col().child(
                div()
                    .pb(space::S4)
                    .hairline_b(ui.p.border)
                    .child(strong(group.title(), ui)),
            );
            for row in in_group {
                if let Row::Field { field, shown } = row {
                    list = list
                        .child(self.setting_row(*field, shown, kind, read_only, &issues, ui, cx));
                }
            }
            body = body.child(list);
        }
        let unknown: Vec<&String> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Unknown { key } => Some(key),
                Row::Field { .. } => None,
            })
            .collect();
        if !unknown.is_empty() {
            let mut list =
                div()
                    .flex()
                    .flex_col()
                    .child(div().pb(space::S4).hairline_b(ui.p.border).child(strong(
                        if global {
                            "Extensions and other keys"
                        } else {
                            "Other"
                        },
                        ui,
                    )));
            for key in unknown {
                let line = super::key_line(&self.config, key);
                list =
                    list.child(
                        div()
                            .py(space::S6)
                            .flex()
                            .items_center()
                            .gap(space::S6)
                            .hairline_b(ui.p.border)
                            .child(mono(key.clone(), ui).flex_1().min_w_0().truncate())
                            .child(muted("The form doesn't edit this option.", ui))
                            .child(
                                text_link(
                                    SharedString::from(format!("config-option-source-{key}")),
                                    "Edit in Source",
                                    ui,
                                )
                                .on_click(cx.listener(
                                    move |app, _, _, cx| app.open_config_source_at(line, cx),
                                )),
                            ),
                    );
            }
            body = body.child(list);
        }
        if let Some(index) = target {
            self.config.settings_scroll.scroll_to_item(index);
        }
        body.id("config-settings")
            .flex_1()
            .min_h_0()
            .pb(space::S7)
            .overflow_y_scroll()
            .track_scroll(&self.config.settings_scroll)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn setting_row(
        &self,
        field: Field,
        shown: &Shown,
        kind: DocKind,
        read_only: bool,
        issues: &[hack_desktop_core::config_edit::validate::Issue],
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_new = self.config.new_option == Some(field.key);
        let path = field.path();
        let error = self
            .config
            .setting_inputs
            .get(field.key)
            .and_then(|input| input.invalid)
            .map(str::to_owned)
            .or_else(|| {
                issues
                    .iter()
                    .find(|issue| {
                        issue.severity == Severity::Error
                            && issue.path.as_ref().is_some_and(|at| at.starts_with(&path))
                    })
                    .map(|issue| issue.message.clone())
            });
        let left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(space::S2)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S4)
                    .child(strong(field.label, ui))
                    .when(is_new, |d| d.child(muted("new", ui)))
                    // Only the global file can set it: a project can't
                    // override it.
                    .when(
                        self.config.global && settings::field(field.key).is_none(),
                        |d| d.child(tag("machine-only", ui)),
                    ),
            )
            .child(muted(field.help, ui))
            .child(
                mono(field.keys(), ui)
                    .type_step(text::SMALL)
                    .text_color(ui.p.text_muted),
            );
        let control = self.setting_control(field, shown, read_only, error.is_some(), ui, cx);
        let mut right = div()
            .w(CONTROL_W)
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(space::S2)
            .child(control)
            .children(error.map(|message| wrapped_error(message, ui)));
        if field.key == "sessions.mux"
            && !self.config.global
            && let super::settings::GlobalMux::Read(Some(global)) = &self.config.global_mux
        {
            right = right.child(self.global_override(global, read_only, ui, cx));
        }
        if is_new {
            right = right.child(muted(field.detail(), ui));
            let removable = !(field.required_native && kind == DocKind::Native);
            if removable && !read_only {
                right = right.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(space::S2)
                        .child(icon(Glyph::Minus, px(12.), ui.p.text_secondary))
                        .child(
                            text_link("config-remove-option", "Remove option", ui).on_click(
                                cx.listener(move |app, _, _, cx| app.remove_option(field, cx)),
                            ),
                        )
                        .child(muted("Deletes the key from the file.", ui)),
                );
            }
        }
        div()
            .id(SharedString::from(format!("config-option-{}", field.key)))
            .py(space::S6)
            .px(space::S4)
            .flex()
            .gap(space::S7)
            .hairline_b(ui.p.border)
            .when(is_new, |d| d.bg(ui.p.selection).rounded(px(4.)))
            .child(left)
            .child(right)
            .into_any_element()
    }

    fn setting_control(
        &self,
        field: Field,
        shown: &Shown,
        read_only: bool,
        invalid: bool,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = |suffix: &str| SharedString::from(format!("config-option-{}-{suffix}", field.key));
        match (field.control, shown) {
            (_, Shown::Other) => {
                let line = super::key_line(&self.config, field.key);
                div()
                    .flex()
                    .items_center()
                    .gap(space::S4)
                    .child(muted("Set to a value the form can't show.", ui))
                    .child(text_link(id("source"), "Edit in Source", ui).on_click(
                        cx.listener(move |app, _, _, cx| app.open_config_source_at(line, cx)),
                    ))
                    .into_any_element()
            }
            (Control::Switch | Control::Pair(..), Shown::On(on)) => {
                let on = *on;
                div()
                    .flex()
                    .items_center()
                    .gap(space::S4)
                    .child(
                        Switch::new(id("switch"))
                            .checked(on)
                            .small()
                            .color(ui.p.text_primary)
                            .disabled(read_only)
                            .on_click(cx.listener(move |app, checked: &bool, _, cx| {
                                app.apply_settings(settings::set_on(field, *checked), cx);
                            })),
                    )
                    .child(muted(if on { "On" } else { "Off" }, ui))
                    .into_any_element()
            }
            (Control::Choice(options), Shown::Text(value)) => {
                let current = options
                    .iter()
                    .find(|(option, _)| option == value)
                    .map_or(value.as_str(), |(_, label)| *label)
                    .to_owned();
                let view = cx.entity().downgrade();
                Button::new(id("choice"))
                    .outline()
                    .w(CONTROL_W)
                    .label(format!("{current}  ⌄"))
                    .disabled(read_only)
                    .dropdown_menu(move |mut menu, _, _| {
                        for (option, label) in options {
                            let view = view.clone();
                            let option = *option;
                            menu =
                                menu.item(PopupMenuItem::new(*label).on_click(move |_, _, cx| {
                                    let _ = view.update(cx, |app, cx| {
                                        if let Some(op) = settings::set_text(field, option) {
                                            app.apply_settings(vec![op], cx);
                                        }
                                    });
                                }));
                        }
                        menu
                    })
                    .into_any_element()
            }
            (Control::Text | Control::Number { .. }, Shown::Text(_)) => {
                let Some(input) = self.config.setting_inputs.get(field.key) else {
                    return div().into_any_element();
                };
                let unit = match field.control {
                    Control::Number { unit, .. } => Some(unit),
                    _ => None,
                };
                div()
                    .h(FIELD_H)
                    .px(space::S4)
                    .flex()
                    .items_center()
                    .gap(space::S2)
                    .rounded(px(4.))
                    .bg(ui.p.surface)
                    .border_1()
                    .border_color(if invalid {
                        ui.p.states.failed.fg
                    } else {
                        ui.p.border_strong
                    })
                    .font_family(ui.mono.clone())
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&input.state)
                                .appearance(false)
                                .small()
                                .disabled(read_only),
                        ),
                    )
                    .children(unit.map(|unit| muted(unit, ui)))
                    .into_any_element()
            }
            _ => div().into_any_element(),
        }
    }

    /// "Overrides global (tmux) · Use global · Open Global config".
    fn global_override(
        &self,
        global: &str,
        read_only: bool,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(space::S2)
            .child(icon(Glyph::Restart, px(12.), ui.p.text_secondary))
            .child(muted(format!("Overrides global ({global})"), ui))
            .when(!read_only, |d| {
                d.child(muted("·", ui)).child(
                    text_link("config-use-global", "Use global", ui).on_click(cx.listener(
                        |app, _, _, cx| {
                            if let Some(field) = settings::field("sessions.mux") {
                                app.remove_option(field, cx);
                            }
                        },
                    )),
                )
            })
            .child(muted("·", ui))
            .child(
                text_link("config-open-global", "Open Global config", ui).on_click(
                    cx.listener(|app, _, window, cx| app.open_global_configuration(window, cx)),
                ),
            )
            .into_any_element()
    }

    fn remove_option(&mut self, field: Field, cx: &mut Context<Self>) {
        let Some((root, _)) = self.settings_tree() else {
            return;
        };
        if self.config.new_option == Some(field.key) {
            self.config.new_option = None;
        }
        self.apply_settings(settings::remove(&root, field), cx);
    }

    pub(super) fn toggle_add_option(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.config.add_option.take().is_some() {
            cx.notify();
            return;
        }
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search options"));
        let sub = cx.subscribe_in(&search, window, |_, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        search.update(cx, |state, cx| state.focus(window, cx));
        self.config.add_option = Some(AddOption { search, _sub: sub });
        cx.notify();
    }

    pub(super) fn pick_option(&mut self, field: Field, cx: &mut Context<Self>) {
        self.config.add_option = None;
        self.config.new_option = Some(field.key);
        self.config.focus_option = Some(field.key);
        self.config.scroll_option = Some((field.key, 2));
        self.apply_settings(settings::add(field), cx);
    }

    fn add_option_popover(
        &self,
        root: &Node,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let popover = self.config.add_option.as_ref()?;
        let query = popover.search.read(cx).value().to_string();
        let scope = self.config.scope();
        let addable = settings::addable_in(scope, root);
        let found = settings::search(&addable, &query);
        let mut list = div().flex().flex_col();
        if found.is_empty() {
            let shown = if query.trim().is_empty() {
                "Every option the form knows is already set.".to_owned()
            } else {
                format!("No option matches “{}”", query.trim())
            };
            list =
                list.child(strong(shown, ui))
                    .child(muted(
                        format!(
                            "{} options the form can add, by key and name.",
                            settings::fields(scope).len()
                        ),
                        ui,
                    ))
                    .child(
                        text_link("config-add-custom-key", "Add a custom key in Source", ui)
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.config.add_option = None;
                                app.config.mode = Mode::Source;
                                cx.notify();
                            })),
                    );
        }
        for &group in Group::of(scope) {
            let in_group: Vec<Field> = found
                .iter()
                .copied()
                .filter(|field| field.group == group)
                .collect();
            if in_group.is_empty() {
                continue;
            }
            list = list.child(
                div()
                    .pt(space::S4)
                    .pb(space::S2)
                    .type_step(text::SMALL)
                    .text_color(ui.p.text_muted)
                    .child(group.title()),
            );
            for field in in_group {
                list = list.child(
                    div()
                        .id(SharedString::from(format!("config-pick-{}", field.key)))
                        .px(space::S4)
                        .py(space::S2)
                        .rounded(px(4.))
                        .flex()
                        .items_center()
                        .gap(space::S4)
                        .cursor_pointer()
                        .hover(|d| d.bg(ui.p.surface_1))
                        // The label keeps its width; a long key truncates.
                        .child(div().flex_shrink_0().child(strong(field.label, ui)))
                        .child(
                            mono(field.keys(), ui)
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_right()
                                .type_step(text::SMALL)
                                .text_color(ui.p.text_muted),
                        )
                        .on_click(cx.listener(move |app, _, _, cx| app.pick_option(field, cx))),
                );
            }
        }
        Some(
            gpui_kit::deferred(
                div()
                    .absolute()
                    .top(px(36.))
                    .right(px(0.))
                    .w(POPOVER_W)
                    .max_h(px(420.))
                    .p(space::S4)
                    .rounded(px(8.))
                    .bg(ui.p.surface)
                    .border_1()
                    .border_color(ui.p.border_strong)
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .child(
                        div()
                            .h(FIELD_H)
                            .px(space::S4)
                            .flex()
                            .items_center()
                            .rounded(px(4.))
                            .border_1()
                            .border_color(ui.p.border_strong)
                            .child(Input::new(&popover.search).appearance(false).small()),
                    )
                    .child(
                        div()
                            .id("config-add-option-list")
                            .overflow_y_scroll()
                            .child(list),
                    ),
            )
            .into_any_element(),
        )
    }
}

/// An error under a 320 px control, wrapping instead of running past it.
/// A small outlined tag beside a label.
fn tag(label: &'static str, ui: &Ui) -> gpui_kit::Div {
    div()
        .px(space::S2)
        .rounded(px(4.))
        .hairline(ui.p.border_strong)
        .type_step(text::SMALL)
        .text_color(ui.p.text_secondary)
        .child(label)
}

fn wrapped_error(message: String, ui: &Ui) -> gpui_kit::Div {
    div()
        .flex()
        .items_start()
        .gap(space::S2)
        .type_step(text::SMALL)
        .text_color(ui.p.states.failed.fg)
        .child(icon(Glyph::CircleAlert, px(14.), ui.p.states.failed.fg))
        .child(div().flex_1().min_w_0().child(message))
}

fn input_value(state: &Entity<InputState>, cx: &Context<HackApp>) -> String {
    state.read(cx).value().to_string()
}

/// For the pane's reset: nothing here outlives a file switch.
pub(super) type Inputs = HashMap<&'static str, SettingInput>;
