//! Config › Services and routes: a table of the file's workloads with their
//! image, port, dependencies and route; a row expands in place to edit them.
//! Every change is a patch on the shared draft.

use std::collections::HashMap;

use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::{
    AnyElement, Context, Entity, Focusable as _, IntoElement, ParentElement as _, SharedString,
    Styled as _, Subscription, Window, div, prelude::*, px,
};
use hack_desktop_core::config_edit::{
    JsonPath, Op,
    json::Node,
    lifecycle::{self, Command},
    services::{self, Field, Row},
    validate::{DocKind, Severity},
};
use hack_desktop_ui::{
    components::{StyledExt as _, Ui, icon},
    icons::Glyph,
    tokens::{space, text},
};

use super::lifecycle::segmented;
use super::{COMPOSE_FILE, mono, muted, project_dir, strong, text_link};
use crate::view::HackApp;

const NAME_W: gpui_kit::Pixels = px(120.);
const PORT_W: gpui_kit::Pixels = px(56.);
const DEPENDS_W: gpui_kit::Pixels = px(140.);
const ROUTE_W: gpui_kit::Pixels = px(140.);
const ROW_H: gpui_kit::Pixels = px(40.);
const FIELD_H: gpui_kit::Pixels = px(32.);

/// The inputs of the expanded service.
pub(super) struct ServiceInputs {
    name: String,
    image: Entity<InputState>,
    hostname: Entity<InputState>,
    port: Entity<InputState>,
    args: Entity<InputState>,
    /// What each input shows, to tell an outside change from typing.
    shown: [String; 4],
    /// A port the draft can't take; Save waits while it is there.
    pub(super) invalid: Option<&'static str>,
    /// Program or Shell, kept here so the choice holds even before there
    /// is a command override to carry it.
    shell: bool,
    _subs: Vec<Subscription>,
}

impl HackApp {
    /// The Services tab's Edit service and Edit route (c17): Config ›
    /// Services and routes with that row expanded and its Image (or Route
    /// host) focused. The Services tab never edits in place, so there is one
    /// editor.
    pub(crate) fn edit_service_in_config(
        &mut self,
        service: String,
        route: bool,
        cx: &mut Context<Self>,
    ) {
        self.set_tab(super::TAB, cx);
        // The row belongs to the selected instance: edit that checkout's
        // config even if Viewing as last chose another.
        if let Some((root, _)) = self.selected_root()
            && self.config_root().as_ref() != Some(&root)
            && let Some((_, choice)) = self
                .config
                .choices
                .iter()
                .find(|(_, choice)| choice.root == root)
                .cloned()
        {
            self.select_config_target(choice, cx);
        }
        // A file opened read-only from Files gives way to the config Hack
        // reads, opened again (not just un-flagged).
        if self.config.viewing.is_some() {
            self.close_viewed(cx);
        }
        let pane = &mut self.config;
        pane.convert = super::convert::Flow::Closed;
        pane.section = super::Section::Services;
        pane.mode = super::Mode::Form;
        if pane.expanded_service.as_deref() != Some(service.as_str()) {
            pane.service_inputs = None;
        }
        pane.expanded_service = Some(service);
        pane.focus_service = Some(route);
        cx.notify();
    }

    fn service_rows(&self) -> Option<(Node, Vec<Row>)> {
        let root = self.config.buffer()?.tree()?.ok()?;
        let rows = services::read(&root);
        Some((root, rows))
    }

    fn apply_services(&mut self, ops: Vec<Op>, cx: &mut Context<Self>) {
        self.edit_config(cx, |buffer| {
            let _ = buffer.edit_all(ops);
        });
    }

    fn service_field(&mut self, field: Field, cx: &mut Context<Self>) {
        let Some(name) = self
            .config
            .service_inputs
            .as_ref()
            .map(|inputs| inputs.name.clone())
        else {
            return;
        };
        let Some((_, rows)) = self.service_rows() else {
            return;
        };
        let Some(row) = rows.iter().find(|row| row.name == name) else {
            return;
        };
        if let Some(ops) = services::set(row, field) {
            self.apply_services(ops, cx);
        }
    }

    /// Live state and routes, only when Config shows the sidebar's own
    /// instance (as Overview does).
    fn live_services(&self) -> HashMap<String, (Option<String>, bool)> {
        let same = self
            .selected_root()
            .is_some_and(|(root, _)| root == self.config.selection.root);
        self.model
            .detail()
            .filter(|detail| same && detail.branch == self.config.selection.branch)
            .map(|detail| {
                detail
                    .services
                    .iter()
                    .map(|service| {
                        (
                            service.name.clone(),
                            (service.route.clone(), service.running),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn service_inputs(&mut self, row: &Row, window: &mut Window, cx: &mut Context<Self>) {
        let values = row_values(row);
        if let Some(inputs) = self.config.service_inputs.as_mut()
            && inputs.name == row.name
        {
            if let Some(command) = &row.command {
                inputs.shell = matches!(command, Command::Shell(_));
            }
            let states = [&inputs.image, &inputs.hostname, &inputs.port, &inputs.args];
            for (index, value) in values.iter().enumerate() {
                if inputs.shown[index] == *value {
                    continue;
                }
                let state = states[index].clone();
                let focused = state.read(cx).focus_handle(cx).is_focused(window);
                if !focused {
                    state.update(cx, |state, cx| state.set_value(value.clone(), window, cx));
                    inputs.shown[index].clone_from(value);
                    if index == 2 {
                        inputs.invalid = None;
                    }
                }
            }
            return;
        }
        let make = |value: &str, placeholder: &str, window: &mut Window, cx: &mut Context<Self>| {
            let (value, placeholder) = (value.to_owned(), placeholder.to_owned());
            cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder(placeholder);
                state.set_value(value, window, cx);
                state
            })
        };
        let image = make(&values[0], "ghcr.io/acme/api:dev", window, cx);
        let hostname = make(&values[1], "api", window, cx);
        let port = make(&values[2], "3000", window, cx);
        let args = make(&values[3], "api --port 3000", window, cx);
        let mut subs = Vec::new();
        for (index, state) in [&image, &hostname, &port, &args].into_iter().enumerate() {
            subs.push(cx.subscribe_in(
                state,
                window,
                move |app, state, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Blur) {
                        // Leaving a field shows what the draft holds.
                        let current = app.config.service_inputs.as_ref().and_then(|inputs| {
                            let name = inputs.name.clone();
                            let (_, rows) = app.service_rows()?;
                            rows.into_iter().find(|row| row.name == name)
                        });
                        if let (Some(row), Some(inputs)) =
                            (current, app.config.service_inputs.as_mut())
                        {
                            let value = row_values(&row)[index].clone();
                            if state.read(cx).value().as_ref() != value.as_str() {
                                state.update(cx, |state, cx| {
                                    state.set_value(value.clone(), window, cx)
                                });
                            }
                            inputs.shown[index] = value;
                            inputs.invalid = None;
                        }
                        cx.notify();
                        return;
                    }
                    if !matches!(event, InputEvent::Change) {
                        return;
                    }
                    let value = state.read(cx).value().to_string();
                    let field = match index {
                        0 => Field::Image(value.trim().to_owned()),
                        1 => Field::Hostname(value.trim().to_owned()),
                        2 => match services::port_problem(&value) {
                            None => {
                                if let Some(inputs) = app.config.service_inputs.as_mut() {
                                    inputs.invalid = None;
                                }
                                Field::Port(value.trim().parse().unwrap_or_default())
                            }
                            Some(problem) => {
                                if let Some(inputs) = app.config.service_inputs.as_mut() {
                                    inputs.invalid = Some(problem);
                                }
                                cx.notify();
                                return;
                            }
                        },
                        _ => {
                            let shell = app
                                .config
                                .service_inputs
                                .as_ref()
                                .is_some_and(|inputs| inputs.shell);
                            Field::Command(if shell {
                                Command::Shell(value)
                            } else {
                                Command::Program(lifecycle::split_args(&value))
                            })
                        }
                    };
                    app.service_field(field, cx);
                },
            ));
        }
        self.config.service_inputs = Some(ServiceInputs {
            name: row.name.clone(),
            image,
            hostname,
            port,
            args,
            shown: values,
            invalid: None,
            shell: matches!(row.command, Some(Command::Shell(_))),
            _subs: subs,
        });
    }

    pub(super) fn config_services(
        &mut self,
        kind: DocKind,
        ui: &Ui,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let header = div()
            .flex()
            .items_center()
            .gap(space::S4)
            .pb(space::S4)
            .child(
                div()
                    .type_step(text::HEADLINE)
                    .text_color(ui.p.text_primary)
                    .child("Services and routes"),
            )
            .child(muted(
                match kind {
                    DocKind::Native => self.config.file_name(),
                    DocKind::Legacy => COMPOSE_FILE.to_owned(),
                },
                ui,
            ))
            .child(div().flex_1())
            // A read-only file (a converted project's, say) gets nothing
            // added to it.
            .when(
                !self
                    .config
                    .buffer()
                    .is_some_and(|buffer| buffer.read_only()),
                |header| {
                    header.child(
                        text_link("config-add-from-catalog", "Add from catalog", ui).on_click(
                            cx.listener(|app, _, _, cx| {
                                app.set_tab(crate::project_header::TAB_CATALOG, cx)
                            }),
                        ),
                    )
                },
            );
        if kind == DocKind::Legacy {
            return self.legacy_services(header, ui, cx);
        }
        let Some((root, rows)) = self.service_rows() else {
            return div().into_any_element();
        };
        let expanded = self.config.expanded_service.clone();
        let read_only = self
            .config
            .buffer()
            .is_some_and(|buffer| buffer.read_only());
        match rows.iter().find(|row| Some(&row.name) == expanded.as_ref()) {
            // A read-only file is only looked at: no inputs that could
            // change a draft nobody can save.
            Some(row) if services::editable(row) && !read_only => {
                let row = row.clone();
                self.service_inputs(&row, window, cx);
                // Edit service / Edit route from the Services tab: focus
                // the field it asked for, once the row's inputs exist.
                if let Some(route) = self.config.focus_service.take()
                    && let Some(inputs) = &self.config.service_inputs
                {
                    let state = if route {
                        inputs.hostname.clone()
                    } else {
                        inputs.image.clone()
                    };
                    state.update(cx, |state, cx| state.focus(window, cx));
                }
            }
            _ => self.config.service_inputs = None,
        }
        let live = self.live_services();
        let issues = self.config.all_issues();
        let mut table = div().flex().flex_col().child(
            div()
                .h(px(28.))
                .px(space::S4)
                .flex()
                .items_center()
                .gap(space::S6)
                .type_step(text::SMALL)
                .text_color(ui.p.text_muted)
                .gap(space::S4)
                .child(div().w(NAME_W).child("Service"))
                .child(div().flex_1().min_w_0().child("Image"))
                .child(div().w(PORT_W).child("Port"))
                .child(div().w(DEPENDS_W).child("Depends on"))
                .child(div().w(ROUTE_W).child("Route")),
        );
        if rows.is_empty() {
            table = table.child(muted(
                "This file has no services yet. Add one from the catalog.",
                ui,
            ));
        }
        for row in &rows {
            let open = expanded.as_ref() == Some(&row.name);
            let (route, running) = live.get(&row.name).cloned().unwrap_or((None, false));
            let has_error = issues.iter().any(|issue| {
                issue.severity == Severity::Error
                    && issue.path.as_ref().is_some_and(|path| {
                        path.starts_with(&JsonPath::parse("/services").key(row.name.clone()))
                    })
            });
            let name = row.name.clone();
            table = table.child(
                div()
                    .id(SharedString::from(format!("config-service-{}", row.name)))
                    .h(ROW_H)
                    .px(space::S4)
                    .flex()
                    .items_center()
                    .gap(space::S4)
                    .cursor_pointer()
                    .when(open, |d| d.bg(ui.p.selection).rounded_t(px(4.)))
                    .when(!open, |d| {
                        d.hairline_b(ui.p.border).hover(|d| d.bg(ui.p.surface_1))
                    })
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.config.expanded_service =
                            if app.config.expanded_service.as_ref() == Some(&name) {
                                None
                            } else {
                                Some(name.clone())
                            };
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(NAME_W)
                            .flex()
                            .items_center()
                            .gap(space::S4)
                            .child(div().size(px(8.)).rounded_full().bg(if has_error {
                                ui.p.states.failed.dot
                            } else if running {
                                ui.p.states.running.dot
                            } else {
                                ui.p.border_strong
                            }))
                            .child(strong(row.name.clone(), ui))
                            .when(row.job, |d| d.child(muted("job", ui))),
                    )
                    .child(
                        mono(
                            row.image.clone().unwrap_or_else(|| {
                                if row.build {
                                    "built from source".into()
                                } else {
                                    "—".into()
                                }
                            }),
                            ui,
                        )
                        .text_color(ui.p.text_secondary)
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                    )
                    .child(
                        mono(
                            row.route
                                .as_ref()
                                .and_then(|route| route.port)
                                .map_or_else(String::new, |port| port.to_string()),
                            ui,
                        )
                        .w(PORT_W),
                    )
                    .child(
                        div()
                            .w(DEPENDS_W)
                            .type_step(text::BODY)
                            .text_color(ui.p.text_primary)
                            .truncate()
                            .child(if row.depends.is_empty() {
                                "—".to_owned()
                            } else {
                                row.depends.join(", ")
                            }),
                    )
                    .child(
                        match route
                            .or_else(|| row.route.as_ref().and_then(|route| route.hostname.clone()))
                        {
                            Some(route) => mono(route, ui).w(ROUTE_W).truncate(),
                            None => muted("internal only", ui).w(ROUTE_W),
                        },
                    ),
            );
            if open {
                table =
                    table.child(self.service_editor(&root, &rows, row, read_only, &issues, ui, cx));
            }
        }
        div()
            .id("config-services")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S4)
                    .pb(space::S7)
                    .child(header)
                    .child(table),
            )
            .into_any_element()
    }

    /// A legacy project keeps services in docker-compose.yml. The form can't
    /// patch YAML yet, so it says where they are and opens that file.
    fn legacy_services(
        &mut self,
        header: gpui_kit::Div,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let root = self.config.selection.root.clone();
        let compose = project_dir(&root).join(COMPOSE_FILE);
        let rel = compose
            .strip_prefix(&root)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| COMPOSE_FILE.to_owned());
        div()
            .flex()
            .flex_col()
            .gap(space::S6)
            .child(header)
            .child(
                div()
                    .p(space::S6)
                    .rounded(px(4.))
                    .bg(ui.p.surface_1)
                    .flex()
                    .flex_col()
                    .gap(space::S4)
                    .child(muted(
                        "This project still uses docker-compose.yml for services and routes. Convert to Hack config to keep everything in one file.",
                        ui,
                    ))
                    .child(
                        div().flex().items_center().gap(space::S4).child(
                            text_link("config-open-compose", format!("Open {rel}"), ui).on_click(cx.listener(
                                move |app, _, _, cx| {
                                    let root = app.config.selection.root.clone();
                                    app.open_hack_file(&root, &rel, cx);
                                },
                            )),
                        ),
                    ),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn service_editor(
        &self,
        root: &Node,
        rows: &[Row],
        row: &Row,
        read_only: bool,
        issues: &[hack_desktop_core::config_edit::validate::Issue],
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editor = div()
            .px(space::S6)
            .pt(space::S4)
            .pb(space::S6)
            .rounded_b(px(4.))
            .bg(ui.p.selection)
            .flex()
            .flex_col()
            .gap(space::S6);
        if read_only && services::editable(row) {
            return editor.child(read_only_service(row, ui)).into_any_element();
        }
        let Some(inputs) = self
            .config
            .service_inputs
            .as_ref()
            .filter(|_| services::editable(row))
        else {
            let line = super::key_line(&self.config, &format!("jobs.{}", row.name));
            return editor
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(space::S4)
                        .child(muted("Jobs are edited in Source.", ui))
                        .child(
                            text_link("config-job-source", "Edit in Source", ui).on_click(
                                cx.listener(move |app, _, _, cx| {
                                    app.open_config_source_at(line, cx)
                                }),
                            ),
                        ),
                )
                .into_any_element();
        };
        let depends_path = JsonPath::parse("/services")
            .key(row.name.clone())
            .key("depends_on");
        let depends_error = issues
            .iter()
            .find(|issue| {
                issue.severity == Severity::Error
                    && issue
                        .path
                        .as_ref()
                        .is_some_and(|path| path.starts_with(&depends_path))
            })
            .map(|issue| issue.message.clone());
        // Depends on: one chip per dependency, then Add.
        let mut chips = div().flex().flex_wrap().items_center().gap(space::S2);
        for (index, name) in row.depends.iter().enumerate() {
            let row_ = row.clone();
            chips = chips.child(
                div()
                    .id(SharedString::from(format!("config-depends-{index}")))
                    .h(px(24.))
                    .px(space::S4)
                    .flex()
                    .items_center()
                    .gap(space::S2)
                    .rounded(px(4.))
                    .border_1()
                    .border_color(ui.p.border_strong)
                    .bg(ui.p.surface)
                    .child(name.clone())
                    .when(!read_only, |d| {
                        d.child(
                            div()
                                .id(SharedString::from(format!("config-undepend-{index}")))
                                .cursor_pointer()
                                .child(icon(Glyph::Close, px(10.), ui.p.text_secondary))
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.apply_services(vec![services::undepend(&row_, index)], cx);
                                })),
                        )
                    }),
            );
        }
        let candidates = services::candidates(rows, row);
        if !read_only && !candidates.is_empty() {
            let view = cx.entity().downgrade();
            let row_ = row.clone();
            let tree = root.clone();
            chips = chips.child(
                Button::new("config-depends-add")
                    .ghost()
                    .small()
                    .label("Add  ⌄")
                    .dropdown_menu(move |mut menu, _, _| {
                        for (name, job) in &candidates {
                            let view = view.clone();
                            let (name, job, row_, tree) =
                                (name.clone(), *job, row_.clone(), tree.clone());
                            menu = menu.item(PopupMenuItem::new(name.clone()).on_click(
                                move |_, _, cx| {
                                    let _ = view.update(cx, |app, cx| {
                                        app.apply_services(
                                            vec![services::depend(&tree, &row_, &name, job)],
                                            cx,
                                        );
                                    });
                                },
                            ));
                        }
                        menu
                    }),
            );
        }
        let first = div()
            .flex()
            .gap(space::S6)
            .child(if row.build {
                // `build` and `image` exclude each other: switching how a
                // service is acquired is a Source edit.
                let line = super::key_line(&self.config, &format!("services.{}.build", row.name));
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .child(label("Image", ui))
                    .child(
                        div()
                            .h(FIELD_H)
                            .flex()
                            .items_center()
                            .gap(space::S4)
                            .child(muted("Built from source", ui))
                            .child(
                                text_link("config-service-build", "Edit in Source", ui).on_click(
                                    cx.listener(move |app, _, _, cx| {
                                        app.open_config_source_at(line, cx)
                                    }),
                                ),
                            ),
                    )
            } else {
                field("Image", &inputs.image, None, ui).flex_1()
            })
            .child(
                div()
                    .w(px(360.))
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .child(label("Depends on", ui))
                    .child(
                        div()
                            .min_h(FIELD_H)
                            .px(space::S2)
                            .py(space::S2)
                            .rounded(px(4.))
                            .bg(ui.p.surface)
                            .border_1()
                            .border_color(if depends_error.is_some() {
                                ui.p.states.failed.fg
                            } else {
                                ui.p.border_strong
                            })
                            .child(chips),
                    )
                    .children(depends_error.map(|message| wrapped_error(message, ui))),
            );
        let restart = row.restart.clone().unwrap_or_else(|| "no".into());
        let view = cx.entity().downgrade();
        let restart_menu = Button::new("config-service-restart")
            .outline()
            .label(format!("{restart}  ⌄"))
            .dropdown_menu(move |mut menu, _, _| {
                for kind in services::RESTART {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(kind).on_click(move |_, _, cx| {
                        let _ = view.update(cx, |app, cx| {
                            app.service_field(Field::Restart(kind.to_owned()), cx)
                        });
                    }));
                }
                menu
            });
        let second = match &row.route {
            Some(_) => div()
                .flex()
                .gap(space::S6)
                .child(field("Route hostname", &inputs.hostname, None, ui).flex_1())
                .child(field("To port", &inputs.port, inputs.invalid, ui).w(px(120.)))
                .child(
                    div()
                        .w(px(200.))
                        .flex()
                        .flex_col()
                        .gap(space::S2)
                        .child(label("Restart", ui))
                        .child(restart_menu),
                ),
            None => {
                let line = super::key_line(&self.config, "routes");
                div()
                    .flex()
                    .gap(space::S6)
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(space::S2)
                            .child(label("Route", ui))
                            .child(
                                div()
                                    .h(FIELD_H)
                                    .flex()
                                    .items_center()
                                    .gap(space::S4)
                                    .child(muted("internal only", ui))
                                    .child(
                                        text_link("config-add-route", "Add a route in Source", ui)
                                            .on_click(cx.listener(move |app, _, _, cx| {
                                                app.open_config_source_at(line, cx)
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w(px(200.))
                            .flex()
                            .flex_col()
                            .gap(space::S2)
                            .child(label("Restart", ui))
                            .child(restart_menu),
                    )
            }
        };
        let shell = inputs.shell;
        let row_ = row.clone();
        let third = div()
            .flex()
            .gap(space::S6)
            .items_end()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .child(label("Command", ui))
                    .child(segmented(
                        "config-service-run-as",
                        ["Program", "Shell"],
                        usize::from(shell),
                        ui,
                        cx,
                        move |app, choice, cx| {
                            if let Some(inputs) = app.config.service_inputs.as_mut() {
                                inputs.shell = choice == 1;
                            }
                            cx.notify();
                            let line = row_.command.as_ref().map(Command::line).unwrap_or_default();
                            let command = if choice == 1 {
                                Command::Shell(line)
                            } else {
                                Command::Program(lifecycle::split_args(&line))
                            };
                            app.service_field(Field::Command(command), cx);
                        },
                    )),
            )
            .child(
                field(
                    if shell { "Shell line" } else { "Arguments" },
                    &inputs.args,
                    None,
                    ui,
                )
                .flex_1(),
            )
            .child(
                div()
                    .w(px(200.))
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .child(label(format!("Env for {}", row.name), ui))
                    .child(
                        div()
                            .h(FIELD_H)
                            .flex()
                            .items_center()
                            .gap(space::S2)
                            .child(muted(format!("{} declared ·", row.env), ui))
                            .child(text_link("config-open-env", "Open in Env", ui).on_click(
                                cx.listener(|app, _, _, cx| app.set_tab(super::ENV_TAB, cx)),
                            )),
                    ),
            );
        editor
            .child(first)
            .child(second)
            .child(third)
            .into_any_element()
    }
}

/// A service in a file that can't be saved: its values, no controls.
fn read_only_service(row: &Row, ui: &Ui) -> gpui_kit::Div {
    let pair = |title: &'static str, value: String| {
        div()
            .flex()
            .flex_col()
            .gap(space::S2)
            .child(label(title, ui))
            .child(mono(
                if value.is_empty() {
                    "—".to_owned()
                } else {
                    value
                },
                ui,
            ))
    };
    let values = row_values(row);
    div()
        .flex()
        .flex_wrap()
        .gap(space::S7)
        .child(pair(
            "Image",
            if row.build {
                "built from source".into()
            } else {
                values[0].clone()
            },
        ))
        .child(pair("Route hostname", values[1].clone()))
        .child(pair("To port", values[2].clone()))
        .child(pair("Restart", row.restart.clone().unwrap_or_default()))
        .child(pair("Command", values[3].clone()))
}

/// What the four inputs show for a row: image, route hostname, route port,
/// command line.
fn row_values(row: &Row) -> [String; 4] {
    [
        row.image.clone().unwrap_or_default(),
        row.route
            .as_ref()
            .and_then(|route| route.hostname.clone())
            .unwrap_or_default(),
        row.route
            .as_ref()
            .and_then(|route| route.port)
            .map_or_else(String::new, |port| port.to_string()),
        row.command.as_ref().map(Command::line).unwrap_or_default(),
    ]
}

/// An error under a field, wrapping instead of running past it.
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

fn label(text_: impl Into<SharedString>, ui: &Ui) -> gpui_kit::Div {
    div()
        .type_step(text::SMALL)
        .text_color(ui.p.text_secondary)
        .child(text_.into())
}

fn field(
    title: &'static str,
    state: &Entity<InputState>,
    error: Option<&'static str>,
    ui: &Ui,
) -> gpui_kit::Div {
    div()
        .flex()
        .flex_col()
        .gap(space::S2)
        .child(label(title, ui))
        .child(
            div()
                .h(FIELD_H)
                .px(space::S4)
                .flex()
                .items_center()
                .rounded(px(4.))
                .bg(ui.p.surface)
                .border_1()
                .border_color(if error.is_some() {
                    ui.p.states.failed.fg
                } else {
                    ui.p.border_strong
                })
                .font_family(ui.mono.clone())
                .child(Input::new(state).appearance(false).small()),
        )
        .children(error.map(|message| super::error_line(message, ui)))
}
