//! Convert to Hack config, for a legacy project (settings in
//! `hack.config.json`, services and routes in `docker-compose.yml`).
//!
//! Preview first, nothing written: `hack config import --dry-run` maps the
//! files and `hack config adopt --dry-run --stop` checks the exact
//! conversion, which alone decides whether Convert may run (see
//! `config_edit::convert::Preview`). Converting moves `docker-compose.yml`
//! and `hack.config.json` into Hack's keeping (`.hack/.internal`) and writes
//! `.hack/hack.project.json`.
//! Convert runs `hack config adopt --stop` in the terminal drawer, where the
//! user sees each step; Undo runs `hack config adopt --rollback`. The app
//! never writes either file itself, and never offers a partial conversion:
//! Convert stays off while anything is refused.

use std::time::SystemTime;

use gpui_kit::{
    AnyElement, Context, ParentElement as _, SharedString, Styled as _, Task, div, prelude::*, px,
};
use hack_desktop_core::config_edit::{
    clock::short_time,
    convert::{self, Document, Preview, Row, Status},
    validate::DocKind,
};
use hack_desktop_ui::{
    components::{StyledExt as _, Ui, action_button, primary_button},
    icons::Glyph,
    tokens::{space, text},
};

use super::{
    COMPOSE_FILE, Mode, PAIRED_W, Section, error_line, muted, project_dir, strong, text_link,
};
use crate::view::HackApp;

/// Where Convert is.
#[derive(Default)]
pub(super) enum Flow {
    #[default]
    Closed,
    /// The CLI is previewing.
    Checking(#[allow(dead_code)] Task<()>),
    Preview(Preview),
    /// Convert (or Undo) is running in the terminal drawer. Only a build
    /// with the terminal runs it.
    #[cfg_attr(not(hack_terminal), allow(dead_code))]
    Running {
        undo: bool,
    },
    #[cfg_attr(not(any(hack_terminal, feature = "screenshots")), allow(dead_code))]
    Done {
        at: SystemTime,
    },
}

impl Flow {
    pub(super) fn is_open(&self) -> bool {
        !matches!(self, Self::Closed)
    }
}

/// The private Docker plugin overlay of the last Convert or Undo command.
/// Only one is kept: a newer command replaces the drawer's last run, and
/// with it the only fallback that could still use the older overlay.
static RETAINED_OVERLAY: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

/// Keep `overlay` for the command that uses it, removing the one before.
#[cfg_attr(not(any(hack_terminal, test)), allow(dead_code))]
fn retain_overlay(overlay: Option<std::path::PathBuf>) {
    let Ok(mut kept) = RETAINED_OVERLAY.lock() else {
        return;
    };
    if let Some(old) = std::mem::replace(&mut *kept, overlay)
        && kept.as_ref() != Some(&old)
    {
        let _ = std::fs::remove_dir_all(old);
    }
}

/// Why Preview waits on a dirty draft.
const UNSAVED: &str = "Save or revert your changes to hack.config.json first: converting reads the files on disk, so unsaved edits would be left out.";

/// c22's "Today and after".
const TODAY_AND_AFTER: [(&str, &str, &str); 4] = [
    (
        "Files you edit",
        "hack.config.json and docker-compose.yml",
        "hack.project.json",
    ),
    (
        "Services and routes",
        "docker-compose.yml",
        "hack.project.json",
    ),
    ("Settings", "hack.config.json", "hack.project.json"),
    ("New services", "docker-compose.yml", "hack.project.json"),
];

impl HackApp {
    fn legacy_project(&self) -> bool {
        !self.config.global
            && self.config.buffer().is_some()
            && self.config.kind() == DocKind::Legacy
    }

    /// Unsaved edits to the open config: both previews and Convert read the
    /// files on disk, so they would leave the edits out, and the converted
    /// project would no longer show them.
    fn convert_blocked_by_draft(&self) -> bool {
        self.config.buffer().is_some_and(|buffer| buffer.is_dirty())
    }

    /// Run the preview: nothing is written.
    pub(super) fn preview_convert(&mut self, cx: &mut Context<Self>) {
        if self.convert_blocked_by_draft() {
            self.config.mode = Mode::Form;
            self.config.convert = Flow::Preview(Preview {
                mapping: Err(UNSAVED.into()),
                conversion: None,
            });
            cx.notify();
            return;
        }
        let root = self.config.selection.root.clone();
        let selection = self.config.selection.clone();
        let source = self.source.pinned().unwrap_or_else(|| self.source.clone());
        self.config.error = None;
        self.config.mode = Mode::Form;
        self.config.convert = Flow::Checking(cx.spawn(async move |this, cx| {
            let preview = cx
                .background_executor()
                .spawn(async move { source.config_convert_preview(&root) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.config.selection != selection
                    || !matches!(app.config.convert, Flow::Checking(_))
                {
                    return;
                }
                app.config.convert = Flow::Preview(preview);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn close_convert(&mut self, cx: &mut Context<Self>) {
        self.config.convert = Flow::Closed;
        cx.notify();
    }

    /// Convert (`adopt --stop`) or Undo (`adopt --rollback`) in the drawer.
    #[cfg(hack_terminal)]
    fn run_convert(&mut self, undo: bool, window: &mut gpui_kit::Window, cx: &mut Context<Self>) {
        use hack_desktop_core::terminal::{
            CommandAvailability, CommandControl, CommandControlSize, CommandExit,
        };
        if !undo && self.convert_blocked_by_draft() {
            self.config.error = Some(UNSAVED.into());
            cx.notify();
            return;
        }
        let selection = self.config.selection.clone();
        let source = self.source.pinned().unwrap_or_else(|| self.source.clone());
        let handoff = match source.config_convert_command(&selection.root, undo) {
            Ok(handoff) => handoff,
            Err(message) => {
                self.config.error = Some(message);
                cx.notify();
                return;
            }
        };
        self.config.error = None;
        // The checked Docker plugin overlay the command runs with. The
        // drawer's last run, and its "Open in Terminal app" fallback, reuse
        // the command, so the overlay is kept until the next Convert or Undo
        // replaces it (or removed at once if this one never starts).
        let cleanup = handoff.cleanup.clone();
        let previous = std::mem::replace(&mut self.config.convert, Flow::Running { undo });
        let started = self.run_drawer_command(
            CommandControl {
                id: format!(
                    "config-{}:{}",
                    if undo { "undo-convert" } else { "convert" },
                    selection.root.display()
                ),
                label: if undo {
                    "hack config adopt --rollback"
                } else {
                    "hack config adopt --stop"
                }
                .into(),
                title: "Terminal".into(),
                availability: CommandAvailability::Ready(handoff.spec),
                size: CommandControlSize::Standard,
                cwd: Some(selection.root.clone()),
                expects_password: false,
            },
            move |app, completion, cx| {
                let ok = completion.exit == CommandExit::Code(0);
                app.command_checked(
                    completion.run,
                    if ok {
                        Ok(())
                    } else if undo {
                        Err("Undo didn't run. Nothing else was changed.".into())
                    } else {
                        Err("Convert didn't finish. The CLI keeps the originals.".into())
                    },
                    cx,
                );
                app.refresh_now_async(cx);
                // The project's pane, even if Global config is open now; a
                // parked pane reads its files again when it comes back.
                let shown = !app.config.global;
                let pane = app.project_pane();
                if pane.selection != selection {
                    return;
                }
                pane.convert = match (ok, undo) {
                    (true, false) => Flow::Done {
                        at: SystemTime::now(),
                    },
                    (true, true) => Flow::Closed,
                    (false, _) => {
                        pane.error = Some(if undo {
                            "Undo didn't run. It works when the project is stopped and hack.project.json is unchanged since converting; the terminal shows the CLI's reason.".into()
                        } else {
                            "Convert didn't finish. The terminal shows which step failed; nothing was switched unless it says so.".into()
                        });
                        Flow::Closed
                    }
                };
                // The files changed on disk: read them again.
                pane.editor = None;
                pane.load = super::Load::Loading;
                pane.load_task = None;
                if shown {
                    app.open_config(cx);
                }
                cx.notify();
            },
            window,
            cx,
        );
        if started {
            retain_overlay(cleanup);
        } else {
            // Never used: only this command's overlay goes. A command still
            // running keeps its own.
            if let Some(dir) = &cleanup {
                let _ = std::fs::remove_dir_all(dir);
            }
            self.config.convert = previous;
            self.config.error =
                Some("Another command is running. Try again when it finishes.".into());
        }
        cx.notify();
    }

    /// Above a converted project's file, shown read-only (HACK-2905): why,
    /// in one sentence, and Undo conversion as the way back.
    pub(super) fn converted_note(&self, ui: &Ui, cx: &mut Context<Self>) -> AnyElement {
        div()
            .pb(space::S4)
            .flex()
            .items_center()
            .gap(space::S4)
            .child(
                muted(
                    "Hack doesn't save hack.project.json after converting, because any change to it makes hack up and Undo refuse; to change the project, stop it, undo the conversion and edit the original files.",
                    ui,
                )
                .flex_1()
                .min_w_0(),
            )
            .when(cfg!(hack_terminal), |row| {
                row.child(
                    text_link("config-converted-undo", "Undo conversion", ui).on_click(cx.listener(
                        |_app, _, _window, _cx| {
                            #[cfg(hack_terminal)]
                            _app.run_convert(true, _window, _cx);
                        },
                    )),
                )
            })
            .into_any_element()
    }

    /// The one-line notice above a legacy project's content. It never goes
    /// away until the project converts, and has no close button.
    pub(super) fn convert_strip(&self, ui: &Ui, cx: &mut Context<Self>) -> Option<AnyElement> {
        // A file opened read-only from Files has its own note instead.
        if !self.legacy_project() || self.config.convert.is_open() || self.config.viewing.is_some()
        {
            return None;
        }
        Some(
            div()
                .mb(space::S4)
                .px(space::S6)
                .py(space::S4)
                .rounded(px(4.))
                .bg(ui.p.surface_1)
                .flex()
                .items_center()
                .gap(space::S4)
                .child(
                    muted(
                        "This project still uses docker-compose.yml for services and routes. Convert to Hack config to keep everything in one file.",
                        ui,
                    )
                    .flex_1()
                    .min_w_0()
                    .truncate(),
                )
                .child(
                    text_link("config-convert-strip", "Convert…", ui)
                        .on_click(cx.listener(|app, _, _, cx| app.preview_convert(cx))),
                )
                .child(
                    text_link("config-convert-what-changes", "What changes", ui).on_click(
                        cx.listener(|app, _, _, cx| {
                            app.config.convert_dismissed = false;
                            app.config.section = Section::Overview;
                            app.config.mode = Mode::Form;
                            cx.notify();
                        }),
                    ),
                )
                .into_any_element(),
        )
    }

    /// Overview's Convert to Hack config panel (c22). Not now folds it to
    /// the strip.
    pub(super) fn convert_panel(&self, ui: &Ui, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.legacy_project() || self.config.convert_dismissed {
            return None;
        }
        let cell = |label: &str, ui: &Ui| muted(label.to_owned(), ui).flex_1().min_w_0();
        let mut table = div().flex().flex_col().child(
            div()
                .flex()
                .gap(space::S6)
                .pb(space::S2)
                .hairline_b(ui.p.border)
                .child(div().w(px(180.)).child(strong("", ui)))
                .child(cell("Today", ui))
                .child(cell("After", ui)),
        );
        for (what, today, after) in TODAY_AND_AFTER {
            table = table.child(
                div()
                    .flex()
                    .gap(space::S6)
                    .py(space::S2)
                    .hairline_b(ui.p.border)
                    .child(div().w(px(180.)).child(strong(what, ui)))
                    .child(cell(today, ui))
                    .child(cell(after, ui)),
            );
        }
        Some(
            div()
                .p(space::S6)
                .rounded(px(4.))
                .hairline(ui.p.border_strong)
                .flex()
                .flex_col()
                .gap(space::S6)
                .child(
                    div()
                        .type_step(text::HEADLINE)
                        .text_color(ui.p.text_primary)
                        .child("Convert to Hack config"),
                )
                .child(muted(
                    "Keep services, routes, lifecycle and settings in one file. Preview first: nothing changes until you convert.",
                    ui,
                ))
                .child(table)
                .child(
                    div()
                        .flex()
                        .gap(space::S4)
                        .child(
                            primary_button("config-convert-preview", Glyph::Play, "Preview conversion", ui)
                                .w(px(200.))
                                .justify_center()
                                .on_click(cx.listener(|app, _, _, cx| app.preview_convert(cx))),
                        )
                        .child(
                            action_button("config-convert-not-now", Glyph::Clock, "Not now", true, ui)
                                .w(px(200.))
                                .justify_center()
                                .on_click(cx.listener(|app, _, _, cx| {
                                    app.config.convert_dismissed = true;
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The preview, the run and the result, in place of the form.
    pub(super) fn convert_view(&self, ui: &Ui, cx: &mut Context<Self>) -> AnyElement {
        let instance = self.instance_label();
        let head = |title: &str, ui: &Ui| {
            div()
                .type_step(text::HEADLINE)
                .text_color(ui.p.text_primary)
                .child(title.to_owned())
        };
        let mut body = div()
            .id("config-convert")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(space::S6)
            .pb(space::S7);
        match &self.config.convert {
            Flow::Closed => {}
            Flow::Checking(_) => {
                body = body
                    .child(head("Convert to Hack config", ui))
                    .child(muted("Checking what converts… Nothing is written.", ui));
            }
            Flow::Running { undo } => {
                body = body.child(head("Convert to Hack config", ui)).child(muted(
                    if *undo {
                        "Putting the original files back. The terminal shows each step."
                    } else {
                        "Converting. The terminal shows each step."
                    },
                    ui,
                ));
            }
            Flow::Done { at } => {
                body = body
                    .child(head(&format!("Converted {}", short_time(*at)), ui))
                    .child(muted(
                        "The project's config is now .hack/hack.project.json.",
                        ui,
                    ))
                    .child(muted(
                        "docker-compose.yml and hack.config.json are kept by Hack, unchanged, so Undo can put them back.",
                        ui,
                    ))
                    .child(muted(
                        format!("{instance} was stopped to convert, with its containers and data kept. Start it again from the header."),
                        ui,
                    ))
                    .child(
                        div()
                            .flex()
                            .gap(space::S4)
                            .child(
                                action_button("config-convert-undo", Glyph::Restart, "Undo conversion", true, ui)
                                    .w(px(200.))
                                    .justify_center()
                                    .on_click(cx.listener(|_app, _, _window, _cx| {
                                        #[cfg(hack_terminal)]
                                        _app.run_convert(true, _window, _cx);
                                    })),
                            )
                            .child(
                                primary_button("config-convert-done", Glyph::Check, "Done", ui)
                                    .w(px(200.))
                                    .justify_center()
                                    .on_click(cx.listener(|app, _, _, cx| app.close_convert(cx))),
                            ),
                    )
                    .child(muted(
                        "Undo works when the project is stopped and hack.project.json is unchanged since converting.",
                        ui,
                    ));
            }
            Flow::Preview(preview) => {
                body = body
                    .child(head("Convert to Hack config", ui))
                    .child(muted("Preview: nothing has been written.", ui));
                body = match preview.table() {
                    Some(report) => body.child(self.mapping_table(&convert::rows(report), ui, cx)),
                    None => body,
                };
                if let Err(message) = &preview.mapping
                    && !preview.ready()
                {
                    body = body.child(error_line(message.clone(), ui));
                }
                let blockers = blocker_lines(preview);
                if !blockers.is_empty() {
                    let mut panel = div()
                        .p(space::S6)
                        .rounded(px(4.))
                        .bg(ui.p.surface_1)
                        .flex()
                        .flex_col()
                        .gap(space::S4)
                        .child(strong("What's in the way", ui));
                    for line in blockers {
                        panel = panel.child(muted(line, ui));
                    }
                    body = body.child(panel.child(muted(
                        "Hack converts the whole project or nothing, so Convert waits until these are fixed.",
                        ui,
                    )));
                }
                if let Some(Err(message)) = &preview.conversion {
                    body = body.child(error_line(message.clone(), ui));
                }
                let ready = preview.ready() && !self.convert_blocked_by_draft();
                body = body.child(
                    div()
                        .pt(space::S4)
                        .flex()
                        .items_center()
                        .gap(space::S4)
                        .child(
                            muted(
                                if ready {
                                    stop_line(&instance, preview.summary())
                                } else {
                                    "Nothing was changed.".to_owned()
                                },
                                ui,
                            )
                            .flex_1()
                            .min_w_0(),
                        )
                        .when(!ready, |row| {
                            row.child(
                                action_button(
                                    "config-convert-check",
                                    Glyph::Restart,
                                    "Check again",
                                    true,
                                    ui,
                                )
                                .w(PAIRED_W)
                                .justify_center()
                                .on_click(cx.listener(|app, _, _, cx| app.preview_convert(cx))),
                            )
                        })
                        .child(
                            action_button(
                                "config-convert-cancel",
                                Glyph::Close,
                                "Cancel",
                                true,
                                ui,
                            )
                            .w(PAIRED_W)
                            .justify_center()
                            .on_click(cx.listener(|app, _, _, cx| app.close_convert(cx))),
                        )
                        // Convert runs in the terminal drawer, which every
                        // macOS build has; screenshots show that build.
                        .child(
                            if ready && (cfg!(hack_terminal) || cfg!(feature = "screenshots")) {
                                primary_button("config-convert-run", Glyph::Check, "Convert", ui)
                                    .w(PAIRED_W)
                                    .justify_center()
                                    .on_click(cx.listener(|_app, _, _window, _cx| {
                                        #[cfg(hack_terminal)]
                                        _app.run_convert(false, _window, _cx);
                                    }))
                                    .into_any_element()
                            } else {
                                action_button(
                                    "config-convert-run",
                                    Glyph::Check,
                                    "Convert",
                                    false,
                                    ui,
                                )
                                .w(PAIRED_W)
                                .justify_center()
                                .into_any_element()
                            },
                        ),
                );
            }
        }
        body.children(self.config.error.clone().map(|error| error_line(error, ui)))
            .into_any_element()
    }

    /// "What maps where": Today, where it goes in hack.project.json, and
    /// whether it converts, with a link to the line of anything refused.
    fn mapping_table(&self, rows: &[Row], ui: &Ui, cx: &mut Context<Self>) -> AnyElement {
        let mut table = div().flex().flex_col().child(
            div()
                .flex()
                .gap(space::S6)
                .pb(space::S2)
                .hairline_b(ui.p.border)
                .child(muted("Today", ui).flex_1().min_w_0())
                .child(muted("Becomes in hack.project.json", ui).flex_1().min_w_0())
                .child(muted("Status", ui).w(px(220.))),
        );
        if rows.is_empty() {
            table = table.child(muted("The CLI listed nothing to convert.", ui).py(space::S4));
        }
        for (index, row) in rows.iter().enumerate() {
            let (label, color) = match row.status {
                Status::Exact => ("Converts", ui.p.text_secondary),
                Status::Normalized => ("Converts, rewritten", ui.p.text_secondary),
                Status::Refused => ("Can't convert yet", ui.p.states.failed.fg),
            };
            let mut status = div().w(px(220.)).flex().flex_col().gap(space::S2).child(
                div()
                    .type_step(text::SMALL_STRONG)
                    .text_color(color)
                    .child(label),
            );
            if let Some(blocker) = &row.blocker {
                let document = blocker.document;
                let line = blocker.line;
                let place = format!("{} line {line}", document.file());
                // The main checkout's local config belongs to another
                // checkout: named, not linked to a file here.
                status = status.child(if document == Document::PrimaryLocal {
                    muted(place, ui).into_any_element()
                } else {
                    text_link(
                        SharedString::from(format!("config-convert-line-{index}")),
                        place,
                        ui,
                    )
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.open_convert_line(document, line, cx);
                    }))
                    .into_any_element()
                });
            }
            table = table.child(
                div()
                    .flex()
                    .items_start()
                    .gap(space::S6)
                    .py(space::S4)
                    .hairline_b(ui.p.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(strong(row.label.clone(), ui))
                            .child(muted(row.document.file(), ui)),
                    )
                    .child(
                        super::mono(row.target.clone().unwrap_or_else(|| "—".into()), ui)
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .child(status),
            );
        }
        table.into_any_element()
    }

    /// A refused line: the config opens in Source at it; docker-compose.yml
    /// opens read-only in Source at it. The preview closes; Check again
    /// reopens it after a fix.
    fn open_convert_line(&mut self, document: Document, line: usize, cx: &mut Context<Self>) {
        self.config.convert = Flow::Closed;
        let root = self.config.selection.root.clone();
        match document {
            Document::Compose => {
                let rel = project_dir(&root)
                    .join(COMPOSE_FILE)
                    .strip_prefix(&root)
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|_| COMPOSE_FILE.to_owned());
                self.open_hack_file(&root, &rel, cx);
                self.config.pending_line = Some(line);
            }
            // This checkout's hack.local.json, shown read-only at the line.
            Document::CheckoutLocal => {
                if let Some(rel) = document.local_path() {
                    self.open_hack_file(&root, rel, cx);
                    self.config.pending_line = Some(line);
                }
            }
            Document::Config => self.open_config_source_at(Some(line), cx),
            // Not linked (another checkout's file).
            Document::PrimaryLocal => {}
        }
        cx.notify();
    }
}

/// What Convert does, with the conversion check's counts: "Hack stops 2
/// containers of feature-search, keeps 1 volume and its data, …".
fn stop_line(instance: &str, summary: Option<convert::Summary>) -> String {
    let plural = |n: u64, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    match summary {
        Some(summary) => format!(
            "Hack {}keeps {} and its data, moves docker-compose.yml and hack.config.json into its keeping and writes hack.project.json. You start {instance} again after.",
            if summary.stops && summary.containers > 0 {
                format!(
                    "stops {} of {instance}, ",
                    plural(summary.containers, "container")
                )
            } else {
                String::new()
            },
            plural(summary.volumes, "volume"),
        ),
        None => format!(
            "Hack stops {instance}, moves docker-compose.yml and hack.config.json into its keeping and writes hack.project.json. You start it again after."
        ),
    }
}

/// Each distinct cause once, with where it is: "docker-compose.yml line 7:
/// Hack config has no place for this yet…".
fn blocker_lines(preview: &Preview) -> Vec<String> {
    let fields = preview.blockers();
    let mut seen: Vec<&str> = Vec::new();
    let mut lines = Vec::new();
    for field in &fields {
        if seen.contains(&field.code.as_str()) {
            continue;
        }
        seen.push(&field.code);
        // A refusal of the whole project has no place in a file.
        lines.push(if field.pointer.is_empty() {
            convert::blocker_message(&field.code)
        } else {
            format!(
                "{} line {}: {}",
                field.document.file(),
                field.line,
                convert::blocker_message(&field.code)
            )
        });
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use hack_desktop_core::config_edit::convert::{parse, parse_adoption};

    /// Real CLI output (`core/tests/fixtures/convert/README.md`).
    macro_rules! fixture {
        ($name:literal) => {
            include_str!(concat!("../../../core/tests/fixtures/convert/", $name))
        };
    }

    #[test]
    fn only_the_last_commands_overlay_is_kept() {
        let base = std::env::temp_dir().join(format!("hack-retain-{}", std::process::id()));
        let (first, second) = (base.join("first"), base.join("second"));
        for dir in [&first, &second] {
            std::fs::create_dir_all(dir).unwrap();
        }
        retain_overlay(Some(first.clone()));
        assert!(first.exists());
        // A newer command replaces the drawer's last run: the older
        // overlay goes, the newer one stays while its fallback can run.
        retain_overlay(Some(second.clone()));
        assert!(!first.exists() && second.exists());
        retain_overlay(None);
        assert!(!second.exists());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn real_previews_read_as_the_user_should_see_them() {
        // A project with a route and no adoptable instance: the routes and
        // networks are named with their lines, and the whole-project
        // refusal says what conversion needs, with no line.
        let blocked = Preview {
            mapping: parse(fixture!("import-route-refused.json")),
            conversion: Some(parse_adoption(fixture!("adopt-dry-no-instance.json"))),
        };
        let lines = blocker_lines(&blocked);
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("docker-compose.yml line 6:"))
        );
        assert!(!blocked.ready());
        assert!(lines.iter().any(|line| {
            line.starts_with(
                "Hack couldn't verify this checkout and its existing Compose resources.",
            ) && line.contains("Check the files and permissions")
                && line.contains("hack up on the Compose backend")
                && !line.contains("dev_host")
        }));
        // The adoptable shape, running: Convert is on and says what it does.
        let ready = Preview {
            mapping: parse(fixture!("import-volumes-refused.json")),
            conversion: Some(parse_adoption(fixture!("adopt-dry-stop-ready.json"))),
        };
        assert!(ready.ready() && blocker_lines(&ready).is_empty());
        assert_eq!(
            stop_line("main", ready.summary()),
            "Hack stops 2 containers of main, keeps 1 volume and its data, moves docker-compose.yml and hack.config.json into its keeping and writes hack.project.json. You start main again after."
        );
    }

    #[test]
    fn each_cause_is_listed_once_with_where_it_is() {
        let report = parse(
            r#"{ "report_version": 1, "complete": false, "fields": [
                { "document": "compose", "pointer": "/services/api/ports/0", "line": 7, "column": 9, "status": "refused", "code": "unsupported_field" },
                { "document": "compose", "pointer": "/services/web/ports/0", "line": 14, "column": 9, "status": "refused", "code": "unsupported_field" },
                { "document": "compose", "pointer": "/services/web/image", "line": 12, "column": 5, "status": "exact", "code": "exact" } ] }"#,
        )
        .unwrap();
        let preview = Preview {
            mapping: Ok(report),
            conversion: None,
        };
        assert!(!preview.ready());
        assert_eq!(
            blocker_lines(&preview),
            [
                "docker-compose.yml line 7: Hack config has no place for this yet. Remove it, or keep the project on docker-compose.yml for now."
            ]
        );
    }
}
