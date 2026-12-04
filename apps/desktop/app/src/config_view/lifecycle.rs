//! Config › Lifecycle: the stages, their steps, the in-place step editor and
//! the Add step dialog. Every change is a patch on the shared draft.

use std::collections::{BTreeSet, HashMap, HashSet};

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
    lifecycle::{self, AddKind, Command, Field, NewStep, Origin, Stage, Step},
    validate::{DocKind, Severity},
};
use hack_desktop_ui::{
    components::{StyledExt as _, Ui, action_button, icon, primary_button},
    icons::Glyph,
    tokens::{space, text},
};

use super::{error_line, mono, muted, strong, text_link};
use crate::view::HackApp;

const NAME_W: gpui_kit::Pixels = px(160.);
const CWD_W: gpui_kit::Pixels = px(120.);
const RUNS_W: gpui_kit::Pixels = px(104.);
const ROW_H: gpui_kit::Pixels = px(36.);
const FIELD_H: gpui_kit::Pixels = px(32.);
const DIALOG_W: gpui_kit::Pixels = px(720.);
const PAIR_W: gpui_kit::Pixels = px(112.);

/// What a step's ⋯ menu item does.
type MenuAction = Box<dyn Fn(&mut HackApp, &mut Context<HackApp>)>;

/// The inputs of the one expanded step.
pub(super) struct StepInputs {
    path: JsonPath,
    /// Text in a field the draft can't take yet (a port out of range).
    /// Save waits while it's there; it lives and dies with these inputs.
    pub(super) invalid: Option<String>,
    name: Entity<InputState>,
    command: Entity<InputState>,
    cwd: Entity<InputState>,
    port: Entity<InputState>,
    /// The values the inputs show, to tell an outside change (Source, undo)
    /// from the user's own typing.
    shown: [String; 4],
    _subs: Vec<Subscription>,
}

/// The Add step dialog.
pub(super) struct AddDialog {
    kind: AddKind,
    shell: bool,
    pub(super) name: Entity<InputState>,
    pub(super) command: Entity<InputState>,
    cwd: Entity<InputState>,
    port: Entity<InputState>,
    /// Fields the user has left (or typed in); only these show errors.
    touched: BTreeSet<&'static str>,
    attempted: bool,
    /// The draft refused the new step.
    failed: Option<String>,
    _subs: Vec<Subscription>,
}

impl AddDialog {
    fn new_step(&self, cx: &gpui_kit::App) -> NewStep {
        NewStep {
            name: self.name.read(cx).value().to_string(),
            command: self.command.read(cx).value().to_string(),
            shell: self.shell,
            cwd: self.cwd.read(cx).value().to_string(),
            port: self.port.read(cx).value().to_string(),
        }
    }
}

/// What every lifecycle row needs, worked out once per render.
struct Rows<'a> {
    kind: DocKind,
    read_only: bool,
    services: &'a [String],
    errors: &'a HashMap<JsonPath, String>,
    root: &'a Node,
}

impl HackApp {
    fn lifecycle_steps(&self) -> Option<(Node, DocKind, Vec<Step>)> {
        let root = self.config.buffer()?.tree()?.ok()?;
        let kind = DocKind::detect(&root);
        let steps = lifecycle::read(&root, kind);
        Some((root, kind, steps))
    }

    /// Apply lifecycle operations to the draft as one undoable edit; nothing
    /// changes unless all of them apply.
    fn apply_lifecycle(&mut self, ops: Vec<Op>, cx: &mut Context<Self>) -> bool {
        let mut ok = true;
        self.edit_config(cx, |buffer| ok = buffer.edit_all(ops).is_ok());
        ok
    }

    fn lifecycle_field(&mut self, field: Field, cx: &mut Context<Self>) {
        let Some(path) = self
            .config
            .step_inputs
            .as_ref()
            .map(|inputs| inputs.path.clone())
        else {
            return;
        };
        let Some((_, kind, steps)) = self.lifecycle_steps() else {
            return;
        };
        let Some(step) = steps.iter().find(|step| step.path == path) else {
            return;
        };
        let renamed = match (&field, step.origin) {
            (Field::Name(name), Origin::NativeProcess) => Some(name.clone()),
            _ => None,
        };
        let Some(ops) = lifecycle::edit(step, kind, field) else {
            return;
        };
        if ops.is_empty() {
            return;
        }
        if self.apply_lifecycle(ops, cx) {
            self.config.step_error = None;
            if let Some(name) = renamed
                && let Some((parent, _)) = path.parent()
            {
                let new = parent.key(name);
                self.config.expanded = Some(new.clone());
                if let Some(inputs) = self.config.step_inputs.as_mut() {
                    inputs.path = new;
                }
            }
        } else if renamed.is_some() {
            self.config.step_error = Some("Another step already has this name.".into());
        }
    }

    fn expand_step(&mut self, path: Option<JsonPath>, cx: &mut Context<Self>) {
        if self.config.expanded == path {
            self.config.expanded = None;
        } else {
            self.config.expanded = path;
        }
        self.config.step_inputs = None;
        self.config.step_error = None;
        cx.notify();
    }

    /// Build or refresh the expanded step's inputs.
    fn step_inputs(&mut self, step: &Step, window: &mut Window, cx: &mut Context<Self>) {
        let values: [String; 4] = std::array::from_fn(|index| field_value(step, index));
        if let Some(inputs) = self.config.step_inputs.as_mut()
            && inputs.path == step.path
        {
            // The draft changed (Source, undo, another field). A field the
            // user is typing in keeps what they typed, even when the draft
            // couldn't take it yet (a half-typed port or quote); the others
            // show the draft.
            let states = [&inputs.name, &inputs.command, &inputs.cwd, &inputs.port];
            for (index, value) in values.iter().enumerate() {
                if inputs.shown[index] == *value {
                    continue;
                }
                let state = states[index].clone();
                let focused = state.read(cx).focus_handle(cx).is_focused(window);
                if !focused && state.read(cx).value().as_ref() != value.as_str() {
                    state.update(cx, |state, cx| state.set_value(value.clone(), window, cx));
                }
                if !focused {
                    inputs.shown[index].clone_from(value);
                    if index == 3 {
                        inputs.invalid = None;
                    }
                }
            }
            return;
        }
        let make = |value: &str, placeholder: &str, window: &mut Window, cx: &mut Context<Self>| {
            let value = value.to_owned();
            let placeholder = placeholder.to_owned();
            cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder(placeholder);
                state.set_value(value, window, cx);
                state
            })
        };
        let name = make(&values[0], "migrate-db", window, cx);
        let command = make(&values[1], "bun run db:migrate", window, cx);
        let cwd = make(&values[2], "repo root", window, cx);
        let port = make(&values[3], "4010", window, cx);
        let mut subs = Vec::new();
        for (index, state) in [&name, &command, &cwd, &port].into_iter().enumerate() {
            subs.push(cx.subscribe_in(
                state,
                window,
                move |app, state, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Blur) {
                        // Leaving a field shows what the draft holds: text the
                        // draft couldn't take (an out-of-range port) is gone,
                        // and so is its error.
                        let current = app.config.step_inputs.as_ref().and_then(|inputs| {
                            let path = inputs.path.clone();
                            let (_, _, steps) = app.lifecycle_steps()?;
                            steps.into_iter().find(|step| step.path == path)
                        });
                        if let (Some(step), Some(inputs)) =
                            (current, app.config.step_inputs.as_mut())
                        {
                            let value = field_value(&step, index);
                            if state.read(cx).value().as_ref() != value.as_str() {
                                state.update(cx, |state, cx| {
                                    state.set_value(value.clone(), window, cx)
                                });
                            }
                            inputs.shown[index] = value;
                        }
                        if let Some(inputs) = app.config.step_inputs.as_mut() {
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
                        0 => Field::Name(value.trim().to_owned()),
                        1 => {
                            let shell = app
                                .lifecycle_steps()
                                .and_then(|(_, _, steps)| {
                                    let path = app.config.step_inputs.as_ref()?.path.clone();
                                    steps.into_iter().find(|step| step.path == path)
                                })
                                .is_none_or(|step| step.command.is_shell());
                            Field::Command(if shell {
                                Command::Shell(value)
                            } else {
                                Command::Program(lifecycle::split_args(&value))
                            })
                        }
                        2 => Field::Cwd(value.trim().to_owned()),
                        _ => match lifecycle::parse_port(&value) {
                            Some(port) => {
                                if let Some(inputs) = app.config.step_inputs.as_mut() {
                                    inputs.invalid = None;
                                }
                                Field::Port(port)
                            }
                            None => {
                                // The draft keeps its port; Save waits until
                                // this field holds a real one or is left.
                                if let Some(inputs) = app.config.step_inputs.as_mut() {
                                    inputs.invalid = Some("Use a port from 1 to 65535.".into());
                                }
                                cx.notify();
                                return;
                            }
                        },
                    };
                    app.lifecycle_field(field, cx);
                },
            ));
        }
        if self.config.focus_step_name {
            self.config.focus_step_name = false;
            name.update(cx, |state, cx| state.focus(window, cx));
        }
        self.config.step_inputs = Some(StepInputs {
            path: step.path.clone(),
            name,
            command,
            cwd,
            port,
            shown: values,
            invalid: None,
            _subs: subs,
        });
    }

    pub(super) fn config_lifecycle(
        &mut self,
        ui: &Ui,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((root, kind, steps)) = self.lifecycle_steps() else {
            return div().into_any_element();
        };
        let read_only = self
            .config
            .buffer()
            .is_some_and(|buffer| buffer.read_only());
        if let Some(path) = self.config.expanded.clone() {
            match steps.iter().find(|step| step.path == path) {
                Some(step) if step.read_only.is_none() && !read_only => {
                    let step = step.clone();
                    self.step_inputs(&step, window, cx);
                }
                _ => {
                    self.config.expanded = None;
                    self.config.step_inputs = None;
                }
            }
        }
        let file = self.config.file_name();
        let meta = match kind {
            DocKind::Native => format!("host in {file}"),
            DocKind::Legacy => format!("lifecycle in {file}"),
        };
        let mut body = div().flex().flex_col().gap(space::S7).pb(space::S7).child(
            div()
                .flex()
                .items_baseline()
                .gap(space::S4)
                .child(
                    div()
                        .type_step(text::HEADLINE)
                        .text_color(ui.p.text_primary)
                        .child("Lifecycle"),
                )
                .child(muted(meta, ui)),
        );
        let services = self.config_service_names();
        let rows = Rows {
            kind,
            read_only,
            services: &services,
            errors: &self.step_errors(&steps),
            root: &root,
        };
        for stage in Stage::ALL {
            let in_stage: Vec<&Step> = steps.iter().filter(|step| step.stage == stage).collect();
            body = body.child(self.lifecycle_stage(stage, &in_stage, &rows, ui, cx));
        }
        div()
            .id("config-lifecycle")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(body)
            .into_any_element()
    }

    /// Each step's first error, found once per render: an issue belongs to
    /// the nearest step whose path holds it.
    fn step_errors(&self, steps: &[Step]) -> HashMap<JsonPath, String> {
        let paths: HashSet<&JsonPath> = steps.iter().map(|step| &step.path).collect();
        let mut errors = HashMap::new();
        for issue in self.config.all_issues() {
            if issue.severity != Severity::Error {
                continue;
            }
            let mut at = issue.path.clone();
            while let Some(path) = at {
                if paths.contains(&path) {
                    errors.entry(path).or_insert_with(|| issue.message.clone());
                    break;
                }
                at = path.parent().map(|(parent, _)| parent);
            }
        }
        errors
    }

    /// Service names from the draft, for "Gets env from".
    fn config_service_names(&self) -> Vec<String> {
        self.config
            .buffer()
            .and_then(|buffer| buffer.tree()?.ok())
            .and_then(|root| {
                root.get(&JsonPath::parse("/services")).map(|services| {
                    services
                        .members()
                        .iter()
                        .map(|member| member.key.clone())
                        .collect()
                })
            })
            .unwrap_or_default()
    }

    fn lifecycle_stage(
        &self,
        stage: Stage,
        steps: &[&Step],
        rows: &Rows<'_>,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let read_only = rows.read_only;
        let header = div()
            .h(px(32.))
            .flex()
            .items_center()
            .gap(space::S4)
            .hairline_b(ui.p.border)
            .child(strong(stage.title(), ui))
            .child(muted(stage.note(), ui).flex_1().min_w_0().truncate())
            .when(!read_only, |row| {
                row.child(
                    ghost_button(
                        SharedString::from(format!("config-add-step-{}", stage.title())),
                        Glyph::Plus,
                        "Add step",
                        ui,
                    )
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.open_add_step(AddKind::Stage(stage), window, cx);
                    })),
                )
            });
        let mut list = div().flex().flex_col().child(header);
        if steps.is_empty() {
            list = list.child(
                div()
                    .h(ROW_H)
                    .flex()
                    .items_center()
                    .child(muted("Nothing runs here.", ui)),
            );
        }
        for step in steps {
            let expanded = self.config.expanded.as_ref() == Some(&step.path);
            list = list.child(self.lifecycle_row(step, expanded, rows, ui, cx));
        }
        list.into_any_element()
    }

    fn lifecycle_row(
        &self,
        step: &Step,
        expanded: bool,
        rows: &Rows<'_>,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Rows {
            kind,
            read_only,
            services,
            ..
        } = *rows;
        let path = step.path.clone();
        let id = SharedString::from(format!("config-step-{}", step.path));
        let error = rows.errors.get(&step.path).cloned();
        let name = if step.name.trim().is_empty() {
            "unnamed".to_owned()
        } else {
            lifecycle::shown(&step.name)
        };
        let mut row = div()
            .id(id)
            .h(ROW_H)
            .px(space::S4)
            .flex()
            .items_center()
            .gap(space::S6)
            .when(!expanded, |row| row.hairline_b(ui.p.border))
            .child(
                div()
                    .w(NAME_W)
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(space::S2)
                    .when(error.is_some() && !expanded, |d| {
                        d.child(div().size(px(8.)).rounded_full().bg(ui.p.states.failed.dot))
                    })
                    .when(step.startup, |d| d.child(tag("startup", ui)))
                    .child(
                        div()
                            .truncate()
                            .type_step(text::BODY_STRONG)
                            .text_color(if step.name.trim().is_empty() {
                                ui.p.text_muted
                            } else {
                                ui.p.text_primary
                            })
                            .child(name),
                    ),
            )
            .child(mono(step.command.shown(), ui).flex_1().min_w_0().truncate())
            .child(
                mono(
                    step.cwd
                        .as_deref()
                        .map_or_else(|| ".".into(), lifecycle::shown),
                    ui,
                )
                .w(CWD_W)
                .flex_shrink_0()
                .truncate()
                .text_color(ui.p.text_muted),
            )
            .child(
                div()
                    .w(RUNS_W)
                    .flex_shrink_0()
                    .flex()
                    .gap(space::S2)
                    .type_step(text::SMALL)
                    .text_color(ui.p.text_secondary)
                    .child(if step.helper() {
                        "shared helper"
                    } else {
                        step.runs()
                    }),
            );
        if step.read_only.is_some() {
            let line = self.step_line(step);
            row = row.child(
                text_link(
                    SharedString::from(format!("config-step-source-{}", step.path)),
                    "Edit in Source",
                    ui,
                )
                .on_click(cx.listener(move |app, _, _, cx| app.open_config_source_at(line, cx))),
            );
        } else if !read_only {
            row = row
                .cursor_pointer()
                .when(!expanded, |row| row.hover(|row| row.bg(ui.p.surface_1)))
                .child(self.step_menu(step, kind, lifecycle::siblings(rows.root, step), cx))
                .on_click(
                    cx.listener(move |app, _, _, cx| app.expand_step(Some(path.clone()), cx)),
                );
        }
        let mut block = div()
            .flex()
            .flex_col()
            .when(expanded, |d| d.bg(ui.p.selection).rounded(px(4.)))
            .child(row);
        if expanded && let Some(inputs) = self.config.step_inputs.as_ref() {
            block = block.child(self.step_editor(step, inputs, kind, services, ui, cx));
        } else if let Some(message) = error.filter(|_| !expanded) {
            block = block.child(
                div()
                    .px(space::S4)
                    .pb(space::S4)
                    .child(error_line(message, ui)),
            );
        }
        block.into_any_element()
    }

    fn step_line(&self, step: &Step) -> Option<usize> {
        let buffer = self.config.buffer()?;
        let root = buffer.tree()?.ok()?;
        let node = root.get(&step.path)?;
        Some(hack_desktop_core::config_edit::json::line_col(buffer.draft(), node.span.start).0)
    }

    /// `peers`: steps in the same array; other rows in the stage (read-only
    /// startup or proxy entries) don't count.
    fn step_menu(
        &self,
        step: &Step,
        kind: DocKind,
        peers: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = cx.entity().downgrade();
        let step = step.clone();
        let reorderable = lifecycle::reorder(&step, 0).is_some();
        let at = step.index.unwrap_or(0);
        Button::new(SharedString::from(format!(
            "config-step-menu-{}",
            step.path
        )))
        .ghost()
        .label("···")
        .dropdown_menu(move |mut menu, _, _| {
            let action = |label: &str, run: MenuAction| {
                let view = view.clone();
                PopupMenuItem::new(label.to_owned()).on_click(move |_, _, cx| {
                    let _ = view.update(cx, |app, cx| run(app, cx));
                })
            };
            let s = step.clone();
            menu = menu.item(action(
                "Duplicate",
                Box::new(move |app, cx| {
                    let Some((root, _, steps)) = app.lifecycle_steps() else {
                        return;
                    };
                    if let Some((op, path)) =
                        lifecycle::duplicate(&root, &s, kind, &lifecycle::names(&steps))
                        && app.apply_lifecycle(vec![op], cx)
                    {
                        app.config.expanded = Some(path);
                        app.config.step_inputs = None;
                    }
                }),
            ));
            if reorderable && at > 0 {
                let s = step.clone();
                menu = menu.item(action(
                    "Move up",
                    Box::new(move |app, cx| {
                        if let Some(op) =
                            s.index.and_then(|index| lifecycle::reorder(&s, index - 1))
                            && app.apply_lifecycle(vec![op], cx)
                        {
                            app.config.expanded = None;
                            app.config.step_inputs = None;
                        }
                    }),
                ));
            }
            if reorderable && at + 1 < peers {
                let s = step.clone();
                menu = menu.item(action(
                    "Move down",
                    Box::new(move |app, cx| {
                        if let Some(op) =
                            s.index.and_then(|index| lifecycle::reorder(&s, index + 1))
                            && app.apply_lifecycle(vec![op], cx)
                        {
                            app.config.expanded = None;
                            app.config.step_inputs = None;
                        }
                    }),
                ));
            }
            for target in Stage::ALL {
                if target == step.stage {
                    continue;
                }
                let s = step.clone();
                menu = menu.item(action(
                    &format!("Move to {}", target.title()),
                    Box::new(move |app, cx| app.move_step_to(&s, target, kind, cx)),
                ));
            }
            let s = step.clone();
            menu.item(action(
                "Delete",
                Box::new(move |app, cx| {
                    if let Some(op) = lifecycle::delete(&s)
                        && app.apply_lifecycle(vec![op], cx)
                    {
                        app.config.expanded = None;
                        app.config.step_inputs = None;
                    }
                }),
            ))
        })
        .into_any_element()
    }

    /// Move a step to another stage, keeping all its fields.
    fn move_step_to(&mut self, step: &Step, target: Stage, kind: DocKind, cx: &mut Context<Self>) {
        let Some((root, _, steps)) = self.lifecycle_steps() else {
            return;
        };
        let Some((ops, path)) =
            lifecycle::move_to(&root, step, target, kind, &lifecycle::names(&steps))
        else {
            return;
        };
        if self.apply_lifecycle(ops, cx) {
            self.config.expanded = Some(path);
            self.config.step_inputs = None;
        }
    }

    fn step_editor(
        &self,
        step: &Step,
        inputs: &StepInputs,
        kind: DocKind,
        services: &[String],
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let issues = self.config.all_issues();
        let issue_at = |key: &str| {
            let path = step.path.key(key);
            issues
                .iter()
                .find(|issue| {
                    issue.severity == Severity::Error
                        && issue.path.as_ref().is_some_and(|at| {
                            at.starts_with(&path)
                                || (key == "name"
                                    && *at == step.path
                                    && step.origin == Origin::NativeProcess)
                        })
                })
                .map(|issue| issue.message.clone())
        };
        let name_error = self.config.step_error.clone().or_else(|| issue_at("name"));
        let command_error = issue_at("command");
        let port_error = inputs.invalid.clone().or_else(|| issue_at("singleton"));
        let name_hint = (kind == DocKind::Native)
            .then_some(hack_desktop_core::config_edit::validate::NAME_HINT);
        let mut editor = div()
            .px(space::S4)
            .pb(space::S7)
            .pt(space::S2)
            .flex()
            .flex_col()
            .gap(space::S6)
            .child(
                div()
                    .flex()
                    .gap(space::S6)
                    .child(
                        field("Name", &inputs.name, name_error, name_hint, false, ui).w(px(240.)),
                    )
                    .child(
                        field("Command", &inputs.command, command_error, None, true, ui).flex_1(),
                    )
                    .child(field("Working folder", &inputs.cwd, None, None, true, ui).w(px(200.))),
            );
        let mut second = div().flex().gap(space::S6).items_start();
        if kind == DocKind::Native {
            let shell = step.command.is_shell();
            let line = step.command.line();
            second = second.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .child(label("Run as", ui))
                    .child(segmented(
                        "config-step-runas",
                        ["Program", "Shell"],
                        usize::from(shell),
                        ui,
                        cx,
                        move |app, choice, cx| {
                            let command = if choice == 1 {
                                Command::Shell(line.clone())
                            } else {
                                Command::Program(lifecycle::split_args(&line))
                            };
                            app.lifecycle_field(Field::Command(command), cx);
                        },
                    ))
                    .child(muted("Shell is for pipes and &&.", ui)),
            );
            let current = step.env_from.clone().unwrap_or_else(|| "Host".into());
            let mut choices = vec![("Host".to_owned(), None)];
            choices.extend(
                services
                    .iter()
                    .map(|name| (name.clone(), Some(name.clone()))),
            );
            let view = cx.entity().downgrade();
            second = second.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .child(label("Gets env from", ui))
                    .child(
                        Button::new("config-step-env")
                            .outline()
                            .label(format!("{current}  ⌄"))
                            .dropdown_menu(move |mut menu, _, _| {
                                for (label, value) in &choices {
                                    let view = view.clone();
                                    let value = value.clone();
                                    menu = menu.item(PopupMenuItem::new(label.clone()).on_click(
                                        move |_, _, cx| {
                                            let _ = view.update(cx, |app, cx| {
                                                app.lifecycle_field(
                                                    Field::EnvFrom(value.clone()),
                                                    cx,
                                                )
                                            });
                                        },
                                    ));
                                }
                                menu
                            }),
                    )
                    .child(muted("Or one of your services.", ui)),
            );
        }
        if step.helper() {
            second = second
                .child(field("Guard port", &inputs.port, port_error, None, true, ui).w(px(120.)))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(space::S2)
                        .child(label("If the port is taken", ui))
                        .child(segmented(
                            "config-step-conflict",
                            ["Fail", "Reuse existing"],
                            usize::from(step.reuse),
                            ui,
                            cx,
                            |app, choice, cx| app.lifecycle_field(Field::Reuse(choice == 1), cx),
                        )),
                );
        }
        editor = editor.child(second);
        editor.into_any_element()
    }

    pub(super) fn open_add_step(
        &mut self,
        kind: AddKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let make = |placeholder: &str, window: &mut Window, cx: &mut Context<Self>| {
            let placeholder = placeholder.to_owned();
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let name = make("check-vpn", window, cx);
        let command = make("scutil --nc status acme-vpn", window, cx);
        let cwd = make("repo root", window, cx);
        let port = make("4010", window, cx);
        let mut subs = Vec::new();
        for (field, state) in [
            ("name", &name),
            ("command", &command),
            ("cwd", &cwd),
            ("port", &port),
        ] {
            subs.push(cx.subscribe(state, move |app, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change | InputEvent::Blur)
                    && let Some(dialog) = app.config.add.as_mut()
                {
                    if matches!(event, InputEvent::Blur) {
                        dialog.touched.insert(field);
                    }
                    cx.notify();
                }
            }));
        }
        name.update(cx, |state, cx| state.focus(window, cx));
        self.config.add = Some(AddDialog {
            kind,
            shell: false,
            name,
            command,
            cwd,
            port,
            touched: BTreeSet::new(),
            attempted: false,
            failed: None,
            _subs: subs,
        });
        cx.notify();
    }

    fn submit_add_step(&mut self, cx: &mut Context<Self>) {
        let Some((root, kind, steps)) = self.lifecycle_steps() else {
            return;
        };
        let Some(dialog) = self.config.add.as_mut() else {
            return;
        };
        let new = dialog.new_step(cx);
        if !new
            .errors(dialog.kind, kind, &lifecycle::names(&steps))
            .is_empty()
        {
            dialog.attempted = true;
            cx.notify();
            return;
        }
        let (op, path) = lifecycle::add(&root, dialog.kind, kind, &new);
        // Close only once the step is in the draft; otherwise keep what was
        // typed and say why.
        if self.apply_lifecycle(vec![op], cx) {
            self.config.add = None;
            self.config.section = super::Section::Lifecycle;
            self.config.expanded = Some(path);
            self.config.step_inputs = None;
            self.config.focus_step_name = true;
        } else if let Some(dialog) = self.config.add.as_mut() {
            dialog.failed = Some(
                "Hack couldn't add the step here. The lifecycle in this file has a shape the form doesn't edit; use Source.".into(),
            );
        }
        cx.notify();
    }

    /// The Add step dialog, drawn over the Config content.
    pub(super) fn config_add_dialog(&self, ui: &Ui, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.config.add.as_ref()?;
        let (root, kind, steps) = self.lifecycle_steps()?;
        let new = dialog.new_step(cx);
        let errors = new.errors(dialog.kind, kind, &lifecycle::names(&steps));
        let show = |field: &'static str| {
            (dialog.attempted || dialog.touched.contains(field))
                .then(|| {
                    errors
                        .iter()
                        .find(|error| error.field == field)
                        .map(|error| error.message.clone())
                })
                .flatten()
        };
        let mut options = div().flex().flex_wrap().gap(space::S4);
        for option in AddKind::ALL {
            let selected = option == dialog.kind;
            options = options.child(
                div()
                    .id(SharedString::from(format!(
                        "config-add-kind-{}",
                        option.title()
                    )))
                    .w(px(332.))
                    .p(space::S6)
                    .rounded(px(4.))
                    .flex()
                    .gap(space::S4)
                    .cursor_pointer()
                    .when(selected, |d| d.bg(ui.p.selection))
                    .when(!selected, |d| d.hover(|d| d.bg(ui.p.surface_1)))
                    .child(radio(selected, ui))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(space::S2)
                            .child(strong(option.title(), ui))
                            .child(muted(option.note(), ui)),
                    )
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(dialog) = app.config.add.as_mut() {
                            dialog.kind = option;
                        }
                        cx.notify();
                    })),
            );
        }
        let offers_run_as = dialog.kind.offers_run_as(kind);
        let command = new.command(dialog.kind, kind);
        let chips = match &command {
            Command::Program(args) if !args.is_empty() => Some(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(space::S2)
                    .child(muted("Runs as", ui))
                    .children(
                        args.iter()
                            .map(|arg| tag(arg.clone(), ui).font_family(ui.mono.clone())),
                    ),
            ),
            _ => None,
        };
        let target = lifecycle::target(&root, dialog.kind, kind, &new.name);
        let can_add = errors.is_empty();
        let mut fields = div().flex().flex_col().gap(space::S6).child(
            div()
                .flex()
                .gap(space::S6)
                .child(
                    field(
                        "Name · required",
                        &dialog.name,
                        show("name"),
                        new.name_hint(kind),
                        false,
                        ui,
                    )
                    .w(px(260.)),
                )
                .child(
                    field(
                        "Command · required",
                        &dialog.command,
                        show("command"),
                        None,
                        true,
                        ui,
                    )
                    .flex_1(),
                ),
        );
        let mut second = div().flex().gap(space::S6).items_start();
        if dialog.kind.needs_port() {
            second = second.child(
                field(
                    "Port · required",
                    &dialog.port,
                    show("port"),
                    None,
                    true,
                    ui,
                )
                .w(px(120.)),
            );
        } else {
            second = second
                .child(field("Working folder", &dialog.cwd, None, None, true, ui).w(px(260.)));
        }
        if offers_run_as {
            second = second.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .child(label("Run as", ui))
                    .child(segmented(
                        "config-add-runas",
                        ["Program", "Shell"],
                        usize::from(dialog.shell),
                        ui,
                        cx,
                        |app, choice, cx| {
                            if let Some(dialog) = app.config.add.as_mut() {
                                dialog.shell = choice == 1;
                            }
                            cx.notify();
                        },
                    )),
            );
        }
        second = second.child(
            div()
                .flex()
                .flex_col()
                .gap(space::S2)
                .child(label("Writes", ui))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(space::S2)
                        .child(mono(target, ui))
                        .child(muted(format!("in {}", self.config.file_name()), ui)),
                ),
        );
        fields = fields
            .child(second)
            .children(chips)
            .children(dialog.failed.clone().map(|message| error_line(message, ui)));
        let foot = div()
            .flex()
            .items_center()
            .gap(space::S4)
            .child(
                muted(
                    if dialog.kind.needs_port() {
                        "Add stays off until the name, command and port are filled."
                    } else {
                        "Shared helper asks for a port instead. Add stays off until required fields are filled."
                    },
                    ui,
                )
                .flex_1(),
            )
            .child(
                action_button("config-add-cancel", Glyph::Close, "Cancel", true, ui)
                    .w(PAIR_W)
                    .justify_center()
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.config.add = None;
                        cx.notify();
                    })),
            )
            .child(
                if can_add {
                    primary_button("config-add-submit", Glyph::Plus, "Add step", ui)
                } else {
                    action_button("config-add-submit", Glyph::Plus, "Add step", false, ui)
                }
                .w(PAIR_W)
                .justify_center()
                .on_click(cx.listener(|app, _, _, cx| app.submit_add_step(cx))),
            );
        let card = div()
            .id("config-add-dialog")
            .w(DIALOG_W)
            .p(space::S7)
            .rounded(px(8.))
            .bg(ui.p.surface)
            .hairline(ui.p.border)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(space::S7)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .child(
                        div()
                            .type_step(text::HEADLINE)
                            .text_color(ui.p.text_primary)
                            .child("Add a lifecycle step"),
                    )
                    .child(muted(
                        "Pick when it runs, then the command. You can reorder steps later.",
                        ui,
                    )),
            )
            .child(options)
            .child(fields)
            .child(foot);
        Some(
            gpui_kit::deferred(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .justify_center()
                    .items_start()
                    .pt(px(24.))
                    .bg(gpui_kit::hsla(0., 0., 0., 0.24))
                    .child(card),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}

/// What the expanded step's input `index` shows for the draft's value:
/// name, command, working folder, first guard port.
fn field_value(step: &Step, index: usize) -> String {
    match index {
        0 => step.name.clone(),
        1 => step.command.line(),
        2 => step.cwd.clone().unwrap_or_default(),
        _ => step
            .ports
            .first()
            .map(ToString::to_string)
            .unwrap_or_default(),
    }
}

fn label(text_: impl Into<SharedString>, ui: &Ui) -> gpui_kit::Div {
    div()
        .type_step(text::SMALL_STRONG)
        .text_color(ui.p.text_primary)
        .child(text_.into())
}

fn tag(text_: impl Into<SharedString>, ui: &Ui) -> gpui_kit::Div {
    div()
        .px(space::S2)
        .rounded(px(4.))
        .hairline(ui.p.border_strong)
        .type_step(text::SMALL)
        .text_color(ui.p.text_secondary)
        .child(text_.into())
}

fn radio(selected: bool, ui: &Ui) -> gpui_kit::Div {
    div()
        .mt(px(2.))
        .size(px(16.))
        .flex_shrink_0()
        .rounded_full()
        .border_1()
        .border_color(ui.p.text_secondary)
        .flex()
        .items_center()
        .justify_center()
        .when(selected, |d| {
            d.border_color(ui.p.text_primary)
                .child(div().size(px(8.)).rounded_full().bg(ui.p.text_primary))
        })
}

fn ghost_button(
    id: impl Into<gpui_kit::ElementId>,
    glyph: Glyph,
    label_: &'static str,
    ui: &Ui,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let p = ui.p;
    div()
        .id(id)
        .h(px(28.))
        .px(space::S4)
        .flex()
        .items_center()
        .gap(space::S2)
        .rounded(px(4.))
        .cursor_pointer()
        .hover(move |d| d.bg(p.surface_1))
        .type_step(text::BODY)
        .text_color(p.text_primary)
        .child(icon(glyph, px(14.), p.text_primary))
        .child(label_)
}

/// A labelled text field. Its border turns to the error colour, with the
/// message under it, when `error` is set; a calm hint shows otherwise.
fn field(
    title: &'static str,
    state: &Entity<InputState>,
    error: Option<String>,
    hint: Option<&'static str>,
    monospace: bool,
    ui: &Ui,
) -> gpui_kit::Div {
    let invalid = error.is_some();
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
                .border_color(if invalid {
                    ui.p.states.failed.fg
                } else {
                    ui.p.border_strong
                })
                .when(monospace, |d| d.font_family(ui.mono.clone()))
                .child(Input::new(state).appearance(false).small()),
        )
        .children(error.map(|message| error_line(message, ui)))
        .when(!invalid, |d| d.children(hint.map(|hint| muted(hint, ui))))
}

/// Two equal segments; `on_pick` gets the picked index.
pub(super) fn segmented(
    id: &'static str,
    labels: [&'static str; 2],
    selected: usize,
    ui: &Ui,
    cx: &mut Context<HackApp>,
    on_pick: impl Fn(&mut HackApp, usize, &mut Context<HackApp>) + Clone + 'static,
) -> gpui_kit::Div {
    let p = ui.p;
    let mut row = div()
        .flex()
        .rounded(px(4.))
        .overflow_hidden()
        .border_1()
        .border_color(p.border_strong);
    for (index, text_) in labels.into_iter().enumerate() {
        let on_pick = on_pick.clone();
        let chosen = index == selected;
        row = row.child(
            div()
                .id((id, index))
                .w(px(120.))
                .h(FIELD_H)
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .type_step(if chosen {
                    text::BODY_STRONG
                } else {
                    text::BODY
                })
                .text_color(if chosen { p.surface } else { p.text_primary })
                .when(chosen, |d| d.bg(p.text_primary))
                .when(!chosen, |d| d.hover(move |d| d.bg(p.surface_1)))
                .child(text_)
                .on_click(cx.listener(move |app, _, _, cx| on_pick(app, index, cx))),
        );
    }
    row
}
