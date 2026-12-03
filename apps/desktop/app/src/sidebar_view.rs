use gpui_kit::base::{Popover, TestSupportExt as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::{AnyElement, Context, Div, Stateful, Window, div, prelude::*, px};
use hack_desktop_core::state::{Action, ProjectState, ServiceView};
use hack_desktop_core::viewmodel::{DetailView, InstanceKey, ListView, Row};

use crate::service_view::ServiceTab;
use hack_desktop_ui::components::glyph_icon;
use hack_desktop_ui::components::{StyledExt as _, Ui, dot, icon, icon_button};
use hack_desktop_ui::icons::Glyph;
use hack_desktop_ui::status::{Status, project_label};
use hack_desktop_ui::tokens::{radius, size, space, text};

use crate::view::HackApp;

fn disclosure(open: bool, ui: &Ui) -> impl IntoElement {
    icon(
        if open {
            Glyph::ChevronDown
        } else {
            Glyph::ChevronRight
        },
        size::ICON,
        ui.p.text_muted,
    )
}

/// A row's caret: its own click target, so it opens or closes the row and
/// never reaches the row's select handler (HACK-2848).
fn caret(
    id: impl Into<gpui_kit::ElementId>,
    open: bool,
    ui: &Ui,
    toggle: impl Fn(&mut HackApp, &mut Context<HackApp>) + 'static,
    cx: &mut Context<HackApp>,
) -> impl IntoElement {
    let p = ui.p;
    div()
        .id(id)
        .flex_none()
        .size(px(18.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(radius::CONTROL)
        .cursor_pointer()
        .hover(move |d| d.bg(p.surface_2))
        .child(disclosure(open, ui))
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            toggle(this, cx);
            cx.notify();
        }))
        .test_support()
}

fn tree_dot(status: Status, ui: &Ui) -> Div {
    if status == Status::Stopped {
        div()
            .size(size::DOT)
            .rounded_full()
            .flex_none()
            .border(px(1.))
            .border_color(ui.p.states.stopped.dot)
    } else {
        dot(status, ui)
    }
}

fn sidebar_row(ui: &Ui) -> Div {
    div()
        .h(size::ROW)
        .flex_none()
        .flex()
        .items_center()
        .rounded(radius::CONTROL)
        .type_step(text::BODY)
        .text_color(ui.p.text_secondary)
}

fn name(label: String, strong: bool, ui: &Ui) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .type_step(if strong {
            text::BODY_STRONG
        } else {
            text::BODY
        })
        .when(strong, |d| d.text_color(ui.p.text_primary))
        .child(label)
}

pub(crate) fn short_path(path: &str) -> String {
    if let Some(home) = std::env::var_os("HOME")
        && let Ok(relative) = std::path::Path::new(path).strip_prefix(home)
    {
        return format!("~/{}", relative.display());
    }
    path.to_owned()
}

fn tag(label: String, ui: &Ui) -> Div {
    div()
        .max_w(px(120.))
        .min_w_0()
        .truncate()
        .type_step(text::MONO)
        .font_family(ui.mono.clone())
        .text_color(ui.p.text_muted)
        .child(label)
}

/// A selectable copy has a CLI instance key. Detached worktrees still have
/// a row, even when the CLI cannot name an isolated instance for them.
struct CopyItem<'a> {
    name: &'a str,
    tag: String,
    glyph: Glyph,
    key: Option<&'a InstanceKey>,
    state: Option<&'a ProjectState>,
    route: Option<&'a str>,
    not_started: bool,
}

fn copies(row: &Row) -> impl Iterator<Item = CopyItem<'_>> {
    std::iter::once(CopyItem {
        name: "main",
        tag: row.root.as_deref().map(short_path).unwrap_or_default(),
        glyph: Glyph::Branch,
        key: Some(&row.key),
        state: Some(&row.state),
        route: row.url.as_deref(),
        not_started: false,
    })
    .chain(row.branches.iter().map(|branch| {
        CopyItem {
            name: &branch.branch,
            tag: if branch.worktree {
                "worktree"
            } else {
                "branch"
            }
            .into(),
            glyph: if branch.worktree {
                Glyph::Worktree
            } else {
                Glyph::Branch
            },
            key: Some(&branch.key),
            state: Some(&branch.state),
            route: branch.url.as_deref(),
            not_started: branch.not_started,
        }
    }))
    .chain(row.unaddressed_worktrees.iter().map(|worktree| CopyItem {
        name: worktree.branch.as_deref().unwrap_or_else(|| {
            worktree
                .path
                .as_deref()
                .and_then(|path| path.rsplit('/').next())
                .unwrap_or("worktree")
        }),
        tag: "worktree".into(),
        glyph: Glyph::Worktree,
        key: None,
        state: None,
        route: None,
        not_started: false,
    }))
}

impl HackApp {
    pub(crate) fn copy_menu(&self, ui: &Ui, cx: &mut Context<Self>) -> impl IntoElement {
        let app = cx.entity().downgrade();
        let p = ui.p;
        let trigger =
            action_icon("copy-more", Glyph::More, "Instance actions", ui).into_any_element();
        Popover::new("copy-menu")
            .anchor(gpui_kit::Anchor::TopRight)
            .trigger_with(move |_, _, _| trigger)
            .content(move |_, _, cx| {
                let popover = cx.entity().downgrade();
                div()
                    .id("copies-details")
                    .px(space::S5)
                    .py(space::S4)
                    .bg(p.surface_1)
                    .hairline(p.border)
                    .rounded(radius::CONTROL)
                    .hover(move |row| row.bg(p.surface_2))
                    .cursor_pointer()
                    .child("Show instances")
                    .on_click(move |_, window, cx| {
                        let _ = popover.update(cx, |popover, cx| popover.dismiss(window, cx));
                        let _ = app.update(cx, |app, cx| {
                            app.set_tab(crate::copies_view::COPIES_TAB, cx)
                        });
                    })
            })
    }

    pub(crate) fn project_tree(&self, list: &ListView, ui: &Ui, cx: &mut Context<Self>) -> Div {
        let selected_key = self.model.selected_key();
        let mut rows: Vec<_> = list
            .running
            .iter()
            .chain(&list.stopped)
            .filter(|row| self.matches(row))
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.running_services));
        let p = ui.p;
        let mut tree = div().flex().flex_col().child(
            div()
                .flex()
                .justify_between()
                .px(space::S4)
                .pt(space::S6)
                .pb(space::S4)
                .type_step(text::SMALL_STRONG)
                .text_color(p.text_muted)
                .child("PROJECTS")
                .child(rows.len().to_string()),
        );
        if rows.is_empty() {
            return tree
                .child(
                    div()
                        .px(space::S4)
                        .py(space::S4)
                        .child("No project matches"),
                )
                .children(self.archived_group(list, ui, cx));
        }
        for row in rows {
            let opened = self.sidebar_open.project_open(&row.name);
            let project = row.name.clone();
            let toggled = row.name.clone();
            let active = row.running_services;
            let status = if active > 0 {
                Status::Running
            } else {
                Status::of(&row.state)
            };
            tree = tree.child(
                sidebar_row(ui)
                    .id(format!("project-{project}"))
                    .px(space::S4)
                    .gap(space::S4)
                    .cursor_pointer()
                    .hover(move |row| row.bg(p.surface_1))
                    .child(caret(
                        format!("project-caret-{project}"),
                        opened,
                        ui,
                        move |this, _| this.sidebar_open.toggle_project(&toggled),
                        cx,
                    ))
                    .child(tree_dot(status, ui))
                    .child(name(project.clone(), true, ui))
                    .when(row.always_on, |row| {
                        row.child(icon(Glyph::Pin, size::ICON, p.text_muted))
                    })
                    .children((active > 0).then(|| {
                        div()
                            .flex_none()
                            .type_step(text::SMALL_STRONG)
                            .text_color(p.text_muted)
                            .child(format!("{active} running"))
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        // A row click selects and opens; the caret only toggles.
                        this.select_project(project.clone(), cx);
                        if let Some(key) = this.model.selected_key() {
                            this.sidebar_open.reveal(&key);
                        }
                    }))
                    .test_support(),
            );
            if !opened {
                continue;
            }
            for (i, copy) in copies(row).enumerate() {
                let expanded = copy.key.is_some_and(|key| self.sidebar_open.copy_open(key));
                let selected = copy.key.is_some()
                    && copy.key == selected_key.as_ref()
                    && self.model.selected_service().is_none();
                let disclosure_el = match copy.key.cloned() {
                    Some(key) => caret(
                        format!("copy-caret-{}-{i}", row.name),
                        expanded,
                        ui,
                        move |this, _| this.sidebar_open.toggle_copy(&key),
                        cx,
                    )
                    .into_any_element(),
                    // A worktree with no instance has no services to show.
                    None => div().size(px(18.)).flex_none().into_any_element(),
                };
                let mut entry = sidebar_row(ui)
                    .id(format!("copy-{}-{i}", row.name))
                    .pl(space::S7)
                    .pr(space::S4)
                    .gap(space::S4)
                    .when(selected, |row| row.bg(p.surface_2))
                    .child(disclosure_el)
                    .child(icon(copy.glyph, size::ICON, p.text_muted))
                    .child(name(copy.name.to_owned(), selected, ui))
                    .child(tag(copy.tag, ui))
                    .child(tree_dot(copy.state.map_or(Status::Unknown, Status::of), ui));
                if let Some(key) = copy.key.cloned() {
                    entry = entry
                        .cursor_pointer()
                        .hover(move |row| row.bg(p.surface_1))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_instance(key.clone(), cx);
                            this.sidebar_open.reveal(&key);
                        }));
                }
                tree = tree.child(entry.test_support());
                // An open copy lists its services, selected or not.
                if let Some(detail) = copy
                    .key
                    .filter(|_| expanded)
                    .and_then(|key| self.model.detail_for(key))
                {
                    // One container per copy: two open copies can list the
                    // same service, and each row needs its own identity
                    // (its hover and actions menu state).
                    let mut services = div()
                        .id(format!("copy-services-{}-{i}", row.name))
                        .flex()
                        .flex_col();
                    for svc in &detail.services {
                        services = services.child(self.sidebar_service(&detail, svc, ui, cx));
                    }
                    tree = tree.child(services.test_support());
                }
            }
        }
        tree.children(self.archived_group(list, ui, cx))
    }

    /// Projects whose folder is gone and worktrees that were removed, kept
    /// out of the list above. Collapsed by default; "Remove all" runs
    /// `hack projects prune`, which lists what it removes and asks first.
    fn archived_group(&self, list: &ListView, ui: &Ui, cx: &mut Context<Self>) -> Option<Div> {
        let entries: Vec<_> = list
            .archived
            .iter()
            .filter(|a| {
                self.filter.is_empty()
                    || a.project.to_lowercase().contains(&self.filter)
                    || a.branch
                        .as_ref()
                        .is_some_and(|b| b.to_lowercase().contains(&self.filter))
            })
            .collect();
        if entries.is_empty() {
            return None;
        }
        let p = ui.p;
        let open = self.archived_open;
        let count = entries.len();
        let mut header = sidebar_row(ui)
            .px(space::S4)
            .gap(space::S4)
            .type_step(text::SMALL_STRONG)
            .text_color(p.text_muted)
            .child(
                div()
                    .id("archived-toggle")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .gap(space::S4)
                    .cursor_pointer()
                    .child(disclosure(open, ui))
                    .child(format!("ARCHIVED ({count})"))
                    .tooltip(|window, cx| {
                        Tooltip::new("Projects and worktrees whose folders no longer exist")
                            .build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.archived_open = !this.archived_open;
                        cx.notify();
                    }))
                    .test_support(),
            );
        if open {
            let enabled = self.live;
            let mut remove = div()
                .id("archived-remove-all")
                .flex_none()
                .px(space::S3)
                .rounded(radius::CONTROL)
                .type_step(text::SMALL)
                .text_color(if enabled {
                    p.text_secondary
                } else {
                    p.text_muted
                })
                .child("Remove all")
                .tooltip(|window, cx| {
                    Tooltip::new(
                        "Runs hack projects prune: it lists what it removes and asks first",
                    )
                    .build(window, cx)
                });
            if enabled {
                remove = remove
                    .cursor_pointer()
                    .hover(move |d| d.bg(p.surface_2).text_color(p.text_primary))
                    .on_click(cx.listener(|this, _, window, cx| this.run_prune(window, cx)));
            }
            header = header.child(remove.test_support());
        }
        let mut group = div().flex().flex_col().pt(space::S5).child(header);
        if !open {
            return Some(group);
        }
        for (i, entry) in entries.into_iter().enumerate() {
            let label = entry.branch.as_ref().map_or_else(
                || entry.project.clone(),
                |branch| format!("{} · {branch}", entry.project),
            );
            let path = entry.path.as_deref().map(short_path).unwrap_or_default();
            group = group.child(
                sidebar_row(ui)
                    .id(("archived", i))
                    .pl(space::S8)
                    .pr(space::S4)
                    .gap(space::S4)
                    .text_color(p.text_muted)
                    .child(icon(
                        if entry.branch.is_some() {
                            Glyph::Worktree
                        } else {
                            Glyph::Directory
                        },
                        size::ICON,
                        p.text_muted,
                    ))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .tooltip(move |window, cx| {
                        Tooltip::new(format!("Folder is missing: {path}")).build(window, cx)
                    }),
            );
        }
        Some(group)
    }

    fn sidebar_service(
        &self,
        detail: &DetailView,
        service: &ServiceView,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = ui.p;
        let service_name = service.name.clone();
        let group = format!("service-{}", service.name);
        let selected = self
            .model
            .selected_service()
            .is_some_and(|s| s.instance == detail.key && s.name == service.name);
        let menu_open = self
            .sidebar_menu
            .as_ref()
            .is_some_and(|(key, name)| *key == detail.key && *name == service.name);
        let menu = if menu_open {
            self.service_menu(detail, service, ui, cx)
                .into_any_element()
        } else {
            div().into_any_element()
        };
        let app = cx.entity().downgrade();
        let menu_name = service.name.clone();
        let menu_key = detail.key.clone();
        let service_key = detail.key.clone();
        let mut actions = div().flex_none().flex().items_center().gap(space::S1);
        if let Some(url) = service_url(service) {
            actions = actions.child(
                action_icon("service-open", Glyph::ExternalLink, "Open in browser", ui)
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        if self.can_run_service_action(detail, service, Action::Stop) {
            let name = service.name.clone();
            let key = detail.key.clone();
            actions = actions.child(
                action_icon("service-stop", Glyph::Stop, "Stop", ui)
                    .test_support()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        // An open copy need not be the selected one: the
                        // action runs on the selected instance, so select
                        // this copy first.
                        if this.model.selected_key().as_ref() != Some(&key) {
                            this.select_instance(key.clone(), cx);
                        }
                        this.run_service_action(key.clone(), &name, Action::Stop, cx);
                    })),
            );
        }
        let more = action_icon("service-more", Glyph::More, "Service actions", ui)
            .test_support()
            .into_any_element();
        actions = actions.child(
            Popover::new("service-menu")
                .open(menu_open)
                .trigger_with(move |_, _, _| more)
                .on_open_change(move |open, window, cx| {
                    let _ = app.update(cx, |app, cx| {
                        if *open {
                            app.select_service(menu_key.clone(), menu_name.clone(), window, cx);
                            app.sidebar_menu = Some((menu_key.clone(), menu_name.clone()));
                        } else if app
                            .sidebar_menu
                            .as_ref()
                            .is_some_and(|(key, name)| *key == menu_key && *name == menu_name)
                        {
                            app.sidebar_menu = None;
                        }
                        cx.notify();
                    });
                })
                .content(move |_, _, _| menu),
        );
        sidebar_row(ui)
            .id(group.clone())
            .group(group.clone())
            .pl(px(40.))
            .pr(space::S4)
            .gap(space::S4)
            .when(selected, |row| row.bg(p.surface_2))
            .when(!selected, |row| row.hover(move |row| row.bg(p.surface_1)))
            .child(tree_dot(Status::of_service(service), ui))
            .child(
                div()
                    .id("select-service")
                    .h_full()
                    .flex()
                    .items_center()
                    .flex_1()
                    .min_w_0()
                    .cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .child(name(service.name.clone(), selected, ui))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_service(service_key.clone(), service_name.clone(), window, cx);
                    }))
                    .test_support(),
            )
            .children(
                service
                    .exit_code
                    .filter(|_| !selected && !service.intentionally_stopped)
                    .map(|code| {
                        tag(format!("exited ({code})"), ui)
                            .id("exit-code")
                            .group_hover(group.clone(), |s| s.invisible())
                    }),
            )
            .child(
                actions
                    .id("service-actions")
                    .when(!selected && !menu_open, |actions| {
                        actions.invisible().group_hover(group, |s| s.visible())
                    }),
            )
            .test_support()
    }

    fn service_menu(
        &self,
        detail: &DetailView,
        svc: &ServiceView,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = ui.p;
        let url = service_url(svc);
        let items = [
            (
                ServiceCommand::Open,
                Glyph::ExternalLink,
                "Open in browser".into(),
                url.is_some(),
            ),
            (
                ServiceCommand::Logs,
                Glyph::Logs,
                "Logs".into(),
                detail.runtime_addressable,
            ),
            (
                ServiceCommand::Shell,
                Glyph::Terminal,
                format!("Shell in {}", svc.name),
                cfg!(hack_terminal) && detail.shells.contains(&svc.name),
            ),
            (
                ServiceCommand::Files,
                Glyph::Directory,
                "Files".into(),
                true,
            ),
            (
                ServiceCommand::Restart,
                Glyph::Restart,
                "Restart".into(),
                self.can_run_service_action(detail, svc, Action::Restart),
            ),
            (
                ServiceCommand::Stop,
                Glyph::Stop,
                "Stop".into(),
                self.can_run_service_action(detail, svc, Action::Stop),
            ),
            (
                ServiceCommand::Copy,
                Glyph::Copy,
                "Copy route".into(),
                url.is_some(),
            ),
        ];
        let mut menu = div()
            .w(px(224.))
            .flex()
            .flex_col()
            .p(space::S2)
            .rounded(radius::PANEL)
            .bg(if matches!(p.mode, hack_desktop_ui::tokens::Mode::Light) {
                p.surface
            } else {
                p.surface_1
            })
            .hairline(p.border);
        for (i, (command, glyph, label, enabled)) in items.into_iter().enumerate() {
            if matches!(command, ServiceCommand::Restart | ServiceCommand::Copy) {
                menu = menu.child(div().mx(space::S4).my(space::S2).hairline_t(p.border));
            }
            let mut item = sidebar_row(ui)
                .id(("service-command", i))
                .px(space::S4)
                .gap(space::S4)
                .text_color(if enabled {
                    p.text_primary
                } else {
                    p.text_muted
                })
                .child(glyph_icon(glyph, size::ICON, p.text_secondary))
                .child(label);
            if enabled {
                let name = svc.name.clone();
                let url = url.clone();
                let key = detail.key.clone();
                item = item
                    .cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .hover(move |row| row.bg(p.surface_2))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.service_command(
                            command,
                            key.clone(),
                            name.clone(),
                            url.as_deref(),
                            window,
                            cx,
                        )
                    }));
            }
            menu = menu.child(item.test_support());
        }
        menu
    }

    fn service_command(
        &mut self,
        command: ServiceCommand,
        key: InstanceKey,
        service: String,
        url: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar_menu = None;
        if self.model.selected_key().as_ref() != Some(&key) {
            cx.notify();
            return;
        }
        if matches!(command, ServiceCommand::Logs | ServiceCommand::Shell)
            && self.model.detail().is_none_or(|d| !d.runtime_addressable)
        {
            cx.notify();
            return;
        }
        match command {
            ServiceCommand::Open => {
                if let Some(url) = url {
                    cx.open_url(url);
                }
            }
            ServiceCommand::Copy => {
                if let Some(url) = url {
                    self.copy_url(url.to_owned(), cx);
                }
            }
            ServiceCommand::Logs => {
                self.select_service(key, service, window, cx);
                // The drawer is the one log view; it filters to this service.
                #[cfg(hack_terminal)]
                self.open_service_logs_in_terminal(window, cx);
                #[cfg(not(hack_terminal))]
                self.set_service_tab(ServiceTab::Logs, window, cx);
            }
            ServiceCommand::Shell => {
                self.select_service(key, service, window, cx);
                self.set_service_tab(ServiceTab::Terminal, window, cx);
            }
            ServiceCommand::Files => {
                self.select_service(key, service, window, cx);
                self.set_service_tab(ServiceTab::Files, window, cx);
            }
            ServiceCommand::Restart => self.run_service_action(key, &service, Action::Restart, cx),
            ServiceCommand::Stop => self.run_service_action(key, &service, Action::Stop, cx),
        }
        cx.notify();
    }

    pub(crate) fn other_copies(
        &self,
        list: &ListView,
        detail: &DetailView,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let project = list
            .running
            .iter()
            .chain(&list.stopped)
            .find(|row| row.name == detail.name)?;
        let p = ui.p;
        let column = gpui_kit::relative(size::SERVICE_COL_FRACTION);
        let mut entries = copies(project)
            .filter(|copy| copy.key != Some(&detail.key))
            .peekable();
        entries.peek()?;
        let mut section = div().pt(space::S9).flex().flex_col().child(
            div()
                .pb(space::S4)
                .type_step(text::SMALL_STRONG)
                .text_color(p.text_muted)
                .child(format!(
                    "OTHER INSTANCES OF {}",
                    project.name.to_uppercase()
                )),
        );
        for (i, copy) in entries.enumerate() {
            let status = copy.state.map_or(Status::Unknown, Status::of);
            let label = match copy.state {
                Some(ProjectState::FailedStart { services }) if !services.is_empty() => {
                    format!("failed to start: {}", services.join(", "))
                }
                _ if copy.not_started => "not started".into(),
                Some(state) => project_label(state),
                None => "unknown".into(),
            };
            let mut row = div()
                .id(("other-copy", i))
                .h(size::TABLE_ROW)
                .flex()
                .items_center()
                .when(i > 0, |row| row.hairline_t(p.border))
                .type_step(text::BODY)
                .text_color(p.text_secondary)
                .child(
                    div()
                        .w(column)
                        .flex_none()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(space::S4)
                        .child(icon(copy.glyph, size::ICON, p.text_secondary))
                        .child(
                            div()
                                .truncate()
                                .text_color(p.text_primary)
                                .child(copy.name.to_owned()),
                        ),
                )
                .child(
                    div()
                        .w(column)
                        .flex_none()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(space::S4)
                        .when(
                            status == Status::Failed || status == Status::Running,
                            |row| row.child(tree_dot(status, ui)),
                        )
                        .child(div().truncate().child(label)),
                )
                .child(div().w(size::CPU_COL + size::MEMORY_COL).flex_none())
                .child(
                    div()
                        .flex_1()
                        .pl(space::S4)
                        .min_w_0()
                        .truncate()
                        .font_family(ui.mono.clone())
                        .type_step(text::MONO)
                        .child(
                            copy.route
                                .map(|url| {
                                    url.trim_start_matches("https://")
                                        .trim_start_matches("http://")
                                })
                                .unwrap_or("—")
                                .to_owned(),
                        ),
                );
            if let Some(key) = copy.key.cloned() {
                row = row
                    .cursor_pointer()
                    .hover(move |row| row.bg(p.surface_1))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.select_instance(key.clone(), cx)),
                    );
            }
            section = section.child(row.test_support());
        }
        Some(section.into_any_element())
    }
}

#[derive(Clone, Copy)]
enum ServiceCommand {
    Open,
    Logs,
    Shell,
    Files,
    Restart,
    Stop,
    Copy,
}

fn action_icon(id: &'static str, glyph: Glyph, label: &'static str, ui: &Ui) -> Stateful<Div> {
    icon_button(id, glyph, ui).tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
}

fn service_url(service: &ServiceView) -> Option<String> {
    let host = service.route.as_deref()?;
    let url = if host.starts_with("http://") || host.starts_with("https://") {
        host.to_owned()
    } else {
        format!("https://{host}")
    };
    Some(url)
}

/// HACK-2848: a caret toggles its row; only a row click selects.
#[cfg(all(test, feature = "screenshots"))]
mod caret_tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, HeadlessAppContext, WindowOptions};
    use hack_desktop_core::fixtures::{self, Fixture};
    use hack_desktop_core::source::FixtureSource;
    use hack_desktop_core::viewmodel::InstanceKey;

    use crate::view::HackApp;

    fn open() -> (HeadlessAppContext, AnyWindowHandle, Entity<HackApp>) {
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
        let (window, app) = cx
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
                        app
                    })
                })
            })
            .expect("open a headless window");
        (cx, window, app)
    }

    fn click(cx: &mut HeadlessAppContext, window: AnyWindowHandle, id: &str) {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click(id.to_owned(), cx);
            window.render_frame(cx);
        })
        .expect("click");
    }

    fn shown(cx: &mut HeadlessAppContext, window: AnyWindowHandle, id: &str) -> bool {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.try_find(id.to_owned()).is_some()
        })
        .expect("find")
    }

    fn selected(cx: &mut HeadlessAppContext, app: &Entity<HackApp>) -> Option<InstanceKey> {
        cx.update(|cx| app.read(cx).model.selected_key())
    }

    #[test]
    fn carets_toggle_rows_without_changing_the_selection() {
        let (mut cx, window, app) = open();
        let main = InstanceKey::project("storefront");
        assert_eq!(selected(&mut cx, &app), Some(main.clone()));
        // The selection opens its project and copy.
        assert!(shown(&mut cx, window, "copy-storefront-0"));
        assert!(shown(&mut cx, window, "service-api"));

        // The selected project's caret collapses it; it stays selected.
        click(&mut cx, window, "project-caret-storefront");
        assert_eq!(selected(&mut cx, &app), Some(main.clone()));
        assert!(!shown(&mut cx, window, "copy-storefront-0"));
        assert!(!shown(&mut cx, window, "service-api"));

        // Another project's caret opens it without selecting it, and the
        // first one can open again alongside it.
        click(&mut cx, window, "project-caret-docs-site");
        click(&mut cx, window, "project-caret-storefront");
        assert_eq!(selected(&mut cx, &app), Some(main.clone()));
        assert!(shown(&mut cx, window, "copy-docs-site-0"));
        assert!(shown(&mut cx, window, "copy-storefront-0"));

        // The selected copy's caret hides its services; it stays selected.
        click(&mut cx, window, "copy-caret-storefront-0");
        assert_eq!(selected(&mut cx, &app), Some(main.clone()));
        assert!(!shown(&mut cx, window, "service-api"));

        // A row click still selects and opens.
        click(&mut cx, window, "project-caret-storefront");
        assert!(!shown(&mut cx, window, "copy-storefront-0"));
        click(&mut cx, window, "project-storefront");
        assert_eq!(selected(&mut cx, &app), Some(main));
        assert!(shown(&mut cx, window, "copy-storefront-0"));
        assert!(shown(&mut cx, window, "service-api"));
    }

    #[test]
    fn an_unselected_copys_stop_selects_it_and_runs() {
        let (mut cx, window, app) = open();
        let feature = cx.update(|cx| {
            app.read(cx)
                .model
                .list()
                .running
                .iter()
                .find(|row| row.name == "storefront")
                .and_then(|row| row.branches.iter().find(|b| b.branch == "feature-search"))
                .map(|b| b.key.clone())
                .expect("feature-search copy")
        });
        cx.update(|cx| app.update(cx, |app, _| app.live = true));
        // Open the feature-search copy without selecting it, and close the
        // selected main copy so only its rows are shown.
        click(&mut cx, window, "copy-caret-storefront-1");
        click(&mut cx, window, "copy-caret-storefront-0");
        assert_eq!(
            selected(&mut cx, &app),
            Some(InstanceKey::project("storefront"))
        );
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window
                .within("copy-services-storefront-1")
                .hover("service-api", cx);
            window.render_frame(cx);
            window
                .within("copy-services-storefront-1")
                .within("service-api")
                .click("service-stop", cx);
            window.render_frame(cx);
        })
        .expect("stop");
        assert_eq!(selected(&mut cx, &app), Some(feature.clone()));
        assert!(
            cx.update(|cx| !app.read(cx).model.can_start(&feature)),
            "the stop was dispatched for the clicked copy"
        );
    }

    #[test]
    fn only_the_clicked_rows_service_menu_opens() {
        let (mut cx, window, app) = open();
        // Two open copies list the same service names.
        click(&mut cx, window, "copy-caret-storefront-1");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find_all("service-api").len(), 2);
            window
                .within("copy-services-storefront-0")
                .hover("service-api", cx);
            window.render_frame(cx);
            window
                .within("copy-services-storefront-0")
                .within("service-api")
                .click("service-more", cx);
            window.render_frame(cx);
            assert_eq!(
                window.find_all(("service-command", 0_usize)).len(),
                1,
                "one menu, not one per row named api"
            );
        })
        .expect("open one menu");
        assert!(
            cx.update(|cx| app.read(cx).sidebar_menu.clone())
                .is_some_and(
                    |(key, name)| key == InstanceKey::project("storefront") && name == "api"
                )
        );
    }
}
