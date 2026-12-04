//! Machine › Global config: the global `hack.config.json` in the same editor
//! as a project's config (Form and Source, the dock, undo, outside changes).
//!
//! The window keeps two Config panes. While Global config is shown, its
//! pane is `HackApp::config` and the project's waits in
//! `HackApp::parked_config`, drafts and all; leaving swaps them back. Every
//! Config path then works on whichever pane is shown, and a pane's own
//! background work checks it is still the one shown before it applies.

use gpui_kit::{
    AnyElement, ClipboardItem, Context, ParentElement as _, Styled as _, Window, div, prelude::*,
    px,
};
use hack_desktop_core::config_edit::validate::Severity;
use hack_desktop_ui::{
    components::{StyledExt as _, Ui, action_button, primary_button},
    icons::Glyph,
    tokens::space,
};

use super::{
    ConfigPane, Load, PAIRED_W, Selection, config_loading, error_line, mono, muted, short_time,
    state_block,
};
use crate::{doctor_view::Pane, view::HackApp};

/// What the second header line says about the file.
const APPLIES: &str = "Applies to every project on this Mac unless a project sets its own value.";

impl HackApp {
    /// Show the pane that belongs on screen: the global one while Machine ›
    /// Global config is open, the project's otherwise. A pane coming back
    /// looks at its file again, since its reads were set aside while parked.
    pub(crate) fn settle_config_pane(&mut self, cx: &mut Context<Self>) {
        let global = self.pane == Pane::Configuration;
        if self.config.global == global {
            return;
        }
        self.config.park();
        std::mem::swap(&mut self.config, &mut self.parked_config);
        self.config.global = global;
        // A read that finished while parked found the other pane and was
        // dropped; start it again.
        self.config.load_task = None;
        if global {
            let recheck = self.config.recheck.take();
            self.open_global_config(cx);
            // Source's checks were waiting to run when it was parked; run
            // them now for the draft as it is (the global file has only
            // the fast checks).
            if recheck.is_some() && self.config.buffer().is_some() {
                self.config.refresh_issues();
            }
        } else {
            let recheck = std::mem::take(&mut self.config.recheck);
            self.sync_config_tab(cx);
            if self.config.choices.is_empty() && self.config.load != Load::Loading {
                self.load_config_copies(cx);
            }
            // The check set aside when it was parked runs again for the
            // draft as it is now, so Save isn't left waiting on it.
            if let Some(legacy_saved) = recheck
                && self.config.buffer().is_some()
            {
                self.config.refresh_issues();
                if legacy_saved {
                    self.check_saved_checkout(cx);
                } else {
                    self.queue_config_check(cx);
                }
            }
        }
    }

    /// The project's pane, shown or parked: where a project-only result
    /// (a restart) lands even if Global config opened meanwhile.
    pub(super) fn project_pane(&mut self) -> &mut ConfigPane {
        if self.config.global {
            &mut self.parked_config
        } else {
            &mut self.config
        }
    }

    /// Machine › Global config.
    pub(crate) fn open_configuration(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.pane = Pane::Configuration;
        self.user_navigated();
        if self.config.global {
            // Already open: look again (the selected CLI's home may have
            // changed, or the last lookup failed).
            self.open_global_config(cx);
        } else {
            self.settle_config_pane(cx);
        }
        cx.notify();
    }

    /// Global config, from a project option that overrides it.
    pub(crate) fn open_global_configuration(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_configuration(window, cx);
    }

    /// Open (or look again at) the global file at the path the selected CLI
    /// uses. A new path or CLI starts a fresh pane; drafts are kept by file.
    ///
    /// Finding the path asks the CLI (`hack daemon status --json`), so it
    /// runs off the UI thread; the pane shows Loading until the first answer.
    pub(crate) fn open_global_config(&mut self, cx: &mut Context<Self>) {
        let cli = self
            .source
            .cli_choice()
            .and_then(|choice| choice.selected.map(|install| install.path));
        let source = self.source.pinned().unwrap_or_else(|| self.source.clone());
        self.config.load_task = Some(cx.spawn(async move |this, cx| {
            let file = cx
                .background_executor()
                .spawn(async move { source.global_config_path() })
                .await;
            let _ = this.update(cx, |app, cx| {
                if !app.config.global {
                    return;
                }
                app.config.load_task = None;
                app.apply_global_path(cli, file, cx);
            });
        }));
        cx.notify();
    }

    fn apply_global_path(
        &mut self,
        cli: Option<std::path::PathBuf>,
        file: Option<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let fresh = self.config.selection.cli != cli
            || file.as_ref() != Some(&self.config.file)
            || self.config.selection.root.as_os_str().is_empty();
        if fresh {
            let buffers = std::mem::take(&mut self.config.buffers);
            let mode = self.config.mode;
            self.config = ConfigPane {
                global: true,
                selection: Selection {
                    cli,
                    root: file
                        .as_ref()
                        .and_then(|file| file.parent())
                        .map(ToOwned::to_owned)
                        .unwrap_or_default(),
                    branch: None,
                    native: false,
                },
                file: file.clone().unwrap_or_default(),
                buffers,
                mode,
                ..ConfigPane::default()
            };
        }
        if file.is_none() {
            self.config.load = Load::Unreadable(
                "Hack couldn't tell where the selected CLI keeps its global config. Check that it runs, then open Global config again."
                    .into(),
            );
            cx.notify();
            return;
        }
        if fresh || self.config.retry_open() || self.config.load == Load::Loading {
            self.open_config(cx);
        } else {
            self.check_config_disk(cx);
        }
        self.watch_config(cx);
        cx.notify();
    }

    pub(crate) fn render_configuration(
        &mut self,
        ui: &Ui,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = match self.config.load.clone() {
            Load::Loading => config_loading("this Mac", ui),
            Load::Missing => self.global_missing(ui, cx),
            Load::Unreadable(message) | Load::Conflict(message) => {
                state_block("Can't read", "The global config can't be read", ui)
                    .child(error_line(message, ui))
                    .child(muted(
                        "Projects use Hack's defaults until it can be read.",
                        ui,
                    ))
                    .into_any_element()
            }
            Load::Ready => self.config_ready(ui, window, cx),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .pt(space::S4)
            .child(body)
            .children(self.config_dock(ui, cx))
            .into_any_element()
    }

    /// "Valid · saved 4:38 PM", "1 unsaved change", "2 problems".
    pub(super) fn global_state_line(&self) -> String {
        let pane = &self.config;
        let Some(buffer) = pane.buffer() else {
            return String::new();
        };
        let errors = pane
            .all_issues()
            .iter()
            .filter(|issue| issue.severity == Severity::Error)
            .count();
        if errors > 0 {
            return format!("{errors} problem{}", if errors == 1 { "" } else { "s" });
        }
        if buffer.is_dirty() {
            let lines = buffer.changed_lines().max(1);
            return format!(
                "{lines} unsaved change{}",
                if lines == 1 { "" } else { "s" }
            );
        }
        match pane.saved_at {
            Some(at) => format!("Valid · saved {}", short_time(at)),
            None => "Valid".to_owned(),
        }
    }

    /// The path, a copy button, and what the file is for.
    pub(super) fn global_path_line(&self, ui: &Ui) -> AnyElement {
        let path = self.config.file.display().to_string();
        let copied = path.clone();
        div()
            .pb(space::S4)
            .flex()
            .items_center()
            .gap(space::S4)
            .child(mono(path, ui).min_w_0().truncate())
            .child(
                action_button("global-config-copy-path", Glyph::Copy, "Copy", true, ui).on_click(
                    move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                    },
                ),
            )
            .child(muted(APPLIES, ui).flex_1().min_w_0().truncate())
            .into_any_element()
    }

    fn global_missing(&self, ui: &Ui, cx: &mut Context<Self>) -> AnyElement {
        let path = self.config.file.display().to_string();
        state_block("No global config", "This Mac has no global config yet", ui)
            .child(muted(
                "Every project uses Hack's defaults. Create the file to set options for all of them.",
                ui,
            ))
            .child(
                div()
                    .h(px(36.))
                    .px(space::S6)
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .hairline(ui.p.border_strong)
                    .child(mono(path, ui).truncate()),
            )
            .child(
                div().flex().gap(space::S4).child(
                    primary_button("global-config-create", Glyph::Plus, "Create", ui)
                        .w(PAIRED_W)
                        .justify_center()
                        .on_click(cx.listener(|app, _, _, cx| app.create_global_config(cx))),
                ),
            )
            .children(
                self.config
                    .error
                    .as_ref()
                    .map(|error| error_line(error.clone(), ui)),
            )
            .into_any_element()
    }

    /// Write an empty object at the global path (never over a file that
    /// appeared meanwhile), then open it.
    fn create_global_config(&mut self, cx: &mut Context<Self>) {
        let file = self.config.file.clone();
        if !self.config.global || file.as_os_str().is_empty() {
            return;
        }
        let created = file
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| {
                use std::io::Write as _;
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&file)
                    .and_then(|mut out| out.write_all(b"{}\n"))
            });
        self.config.error = match created {
            Ok(()) => None,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => None,
            Err(_) => Some("Hack couldn't create the file. Check the folder's permissions.".into()),
        };
        self.open_config(cx);
        cx.notify();
    }
}

/// Example global file for fixtures and screenshots; the path doesn't exist.
pub(crate) const FIXTURE_PATH: &str = "/work/user/.hack/hack.config.json";
pub(crate) const FIXTURE: &str = r#"{
  "default_domain": "hack.local",
  "sessions": { "mux": "tmux" },
  "proxy": { "bind_address": "127.0.0.1" },
  "logging": { "enabled": true },
  "controlPlane": {
    "daemon": { "autoStart": true },
    "extensions": { "dance.hack.cloudflare": { "enabled": true } }
  }
}
"#;

impl HackApp {
    /// Fixtures: Global config in a given state, built from [`FIXTURE`].
    pub(crate) fn show_configuration_fixture(
        &mut self,
        name: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pane = Pane::Configuration;
        if !self.config.global {
            std::mem::swap(&mut self.config, &mut self.parked_config);
            self.config.global = true;
        }
        let file = std::path::PathBuf::from(FIXTURE_PATH);
        self.config.selection.root = file.parent().map(ToOwned::to_owned).unwrap_or_default();
        self.config.file = file.clone();
        match name {
            "config-loading" | "global-config-loading" => self.config.load = Load::Loading,
            "config-error" => {
                self.config.load = Load::Unreadable(
                    "Hack couldn't read hack.config.json. Check the folder's permissions.".into(),
                );
            }
            "global-config-missing" => self.config.load = Load::Missing,
            _ => {
                let mut buffer = hack_desktop_core::config_edit::Buffer::from_text(
                    &file,
                    hack_desktop_core::config_edit::Format::Json,
                    FIXTURE,
                );
                if matches!(name, "config-invalid" | "global-config-invalid") {
                    buffer.set_text(&FIXTURE.replace("hack.local", "localhost"));
                }
                self.config.buffers.insert(file, buffer);
                self.config.load = Load::Ready;
                self.config.refresh_issues();
                if matches!(name, "config-saved" | "global-config-saved") {
                    self.config.saved_at = Some(std::time::SystemTime::now());
                }
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_pane_reads_with_the_global_catalog() {
        let pane = ConfigPane {
            global: true,
            ..ConfigPane::default()
        };
        assert_eq!(
            pane.scope(),
            hack_desktop_core::config_edit::settings::Scope::Global
        );
        // The CLI has no check for this file; Save waits only on the fast
        // checks.
        assert!(pane.cli_settled());
        let issues = pane.fast_checks(r#"{ "default_domain": "localhost" }"#);
        assert_eq!(issues.len(), 1);
    }

    #[test]
    fn a_parked_pane_drops_its_pending_check_and_remembers_it() {
        let mut pane = ConfigPane {
            cli: super::super::CliState::Checking,
            ..ConfigPane::default()
        };
        pane.park();
        // Nothing left to land on the pane shown instead, and Save doesn't
        // wait on a check that no longer runs: it is queued again on return.
        assert!(matches!(pane.cli, super::super::CliState::Idle));
        assert!(pane.check_task.is_none() && pane.source_task.is_none());
        assert_eq!(pane.recheck, Some(false));
        let mut idle = ConfigPane::default();
        idle.park();
        assert_eq!(idle.recheck, None);
    }
}
