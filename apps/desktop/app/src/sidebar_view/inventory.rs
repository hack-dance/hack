//! A separate, read-only view. It never participates in the daemon model,
//! lifecycle targeting, terminal selection or live project counters.
use std::sync::Arc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::{Context, Div, div, prelude::*, px};
use hack_desktop_core::cli_choice::Channel;
use hack_desktop_core::source::compose_inventory::Inventory;
use hack_desktop_ui::components::{StyledExt as _, Ui, action_button, caption};
use hack_desktop_ui::icons::Glyph;
use hack_desktop_ui::tokens::{space, text};

use super::{name, sidebar_row};
use crate::view::HackApp;

#[derive(Default)]
pub(crate) enum ComposeView {
    #[default]
    Idle,
    Reading(Arc<()>),
    Failed,
    Ready(Inventory),
}

impl ComposeView {
    fn finish(&mut self, request: &Arc<()>, result: Option<Inventory>) {
        if matches!(self, Self::Reading(current) if Arc::ptr_eq(request,current)) {
            *self = result.map_or(Self::Failed, Self::Ready);
        }
    }
}

impl HackApp {
    pub(crate) fn can_check_compose(&self) -> bool {
        self.model.project_list_readable()
            && self.model.snapshot().is_some_and(|s| {
                s.daemon_matches()
                    && (s.projects.registry_only
                        || s.projects
                            .projects
                            .iter()
                            .all(|row| row.is_native() || row.folder_missing()))
            })
            && self
                .source
                .cli_choice()
                .and_then(|c| c.selected)
                .is_some_and(|i| i.channel == Channel::Prerelease)
    }

    fn check_compose(&mut self, cx: &mut Context<Self>) {
        if !self.can_check_compose() || matches!(self.compose_view, ComposeView::Reading(_)) {
            return;
        }
        let Some(source) = self.source.pinned() else {
            self.compose_view = ComposeView::Failed;
            cx.notify();
            return;
        };
        let request = Arc::new(());
        self.compose_view = ComposeView::Reading(request.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { source.compose_inventory() })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.can_check_compose() {
                    app.compose_view.finish(&request, result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn compose_sidebar(&self, ui: &Ui, cx: &mut Context<Self>) -> Div {
        let hint = |label: String| {
            div()
                .flex_none()
                .type_step(text::SMALL)
                .text_color(ui.p.text_secondary)
                .child(label)
        };
        let saved = self
            .model
            .snapshot()
            .is_some_and(|s| s.projects.registry_only);
        let empty = self
            .model
            .snapshot()
            .is_some_and(|s| s.projects.projects.is_empty());
        let mut panel = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(space::S4)
            .px(space::S4)
            .child(caption(if empty { "Projects" } else { "Compose" }, ui))
            .child(hint(
                if empty {
                    "No projects in this preview. Check your Compose list here."
                } else if saved {
                    "Live status unavailable. Check Compose separately."
                } else {
                    "Your Native list excludes the shared Compose stack."
                }
                .into(),
            ));
        let (label, glyph) = match self.compose_view {
            ComposeView::Idle => ("Check Compose", Glyph::Search),
            ComposeView::Reading(_) => return panel.child(hint("Checking Compose…".into())),
            _ => ("Refresh Compose", Glyph::Restart),
        };
        let focus = gpui_kit::BoxShadow::new(px(0.), px(0.), ui.p.accent)
            .spread_radius(px(1.))
            .inset();
        panel = panel.child(
            action_button("check-compose-inventory", glyph, label, true, ui)
                .focusable()
                .tab_stop(true)
                .role(gpui_kit::Role::Button)
                .aria_label(label.to_owned())
                .focus_visible(move |row| row.shadow(vec![focus]))
                .on_click(cx.listener(|app, _, _, cx| app.check_compose(cx)))
                .test_support(),
        );
        let inventory = match &self.compose_view {
            ComposeView::Idle => {
                return panel.child(hint(
                    "Reads your Docker context once. No projects will start.".into(),
                ));
            }
            ComposeView::Failed => {
                return panel.child(hint(
                    "Couldn’t read the Compose list. Try again or open Doctor.".into(),
                ));
            }
            ComposeView::Reading(_) => return panel,
            ComposeView::Ready(items) => items,
        };
        panel = panel.child(caption("Compose snapshot", ui)).child(hint(
            "Read only. For logs, run HACK_RUNTIME_BACKEND=compose hack logs in the project folder.".into(),
        ));
        if !inventory.runtime_ok {
            panel = panel.child(hint(
                "Docker status unavailable. Showing saved names only.".into(),
            ));
        }
        if inventory.missing > 0 {
            panel = panel.child(hint(format!(
                "Unavailable folders hidden · {}",
                inventory.missing
            )));
        }
        if inventory.rows.is_empty() {
            return if inventory.runtime_ok {
                panel.child(hint("No Compose projects to show.".into()))
            } else {
                panel
            };
        }
        let mut rows = div().flex().flex_col().flex_none();
        let mut matched = false;
        for item in &inventory.rows {
            if !item.name.to_lowercase().contains(&self.filter) {
                continue;
            }
            matched = true;
            let mut row = div().flex().flex_col().flex_none().child(
                sidebar_row(ui)
                    .gap(space::S2)
                    .child(name(item.name.clone(), false, ui))
                    .child(hint(item.status.to_owned())),
            );
            if !item.registered {
                row = row.child(hint("Unregistered".into()));
            }
            rows = rows.child(row);
        }
        if !matched {
            return panel.child(hint("No project matches".into()));
        }
        panel.child(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_read_cannot_replace_another_preview_or_daemon_list() {
        let old = Arc::new(());
        let mut view = ComposeView::Idle;
        view.finish(&old, None);
        assert!(matches!(view, ComposeView::Idle));
        let new = Arc::new(());
        view = ComposeView::Reading(new.clone());
        view.finish(&old, None);
        assert!(matches!(view, ComposeView::Reading(_)));
        view.finish(&new, None);
        assert!(matches!(view, ComposeView::Failed));
    }
}
