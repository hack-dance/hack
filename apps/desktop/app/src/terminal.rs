//! The terminal panel (feature `terminal`; DESIGN-V1.md, "Terminal panel"):
//! an edge-to-edge panel docked at the bottom of the detail pane, one per
//! project or branch instance, with a drag handle, a tab strip and the
//! terminal.
//!
//! The `term` crate owns the PTYs, the emulator and session teardown
//! (`TerminalPanel`, embedded here so the app draws the design v1 chrome and
//! handles the panel actions). The app owns each PTY and runs the CLI in it:
//!
//! | Tab | What runs, in the instance's checkout |
//! |---|---|
//! | Logs (first, not closable) | `hack logs [--branch b] [--no-follow] --tail 500 --pretty`, read-only |
//! | Shell in a service | `hack exec [--branch b] <service> -- bash`, then `sh` |
//! | Host shell | the user's login shell |
//! | Host shell with env | `hack host shell --env <overlay> --scope <scope>` |
//!
//! It passes subcommands, validated names and a shell name only. It never
//! builds an environment and never sees a value: it sets the terminal's
//! identity (`TERM`, `COLORTERM`, `TERM_PROGRAM`) and, for a CLI tab, what
//! the core sets on every CLI call: the instance's backend
//! (`HACK_RUNTIME_BACKEND=native|compose`), so a shell or log stream targets
//! the instance's own backend, and the app's `PATH` with empty and relative
//! entries removed, so a file in the checkout cannot stand in for a tool the
//! CLI runs. A plain host shell keeps the user's `PATH`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Entity, IntoElement, MouseButton, ParentElement,
    SharedString, Styled, TestSupportExt as _, Window, div, prelude::*, px, relative,
};
use hack_desktop_core::viewmodel::{DetailView, InstanceKey, RuntimeTarget};
use hack_desktop_term::ghostty_config::{ConfigEnv, GhosttyLook};
use hack_desktop_term::launch::{
    self, HackCli, Launch, LoginShell, Name, SessionKind, SessionPlan, TermChoice,
};
use hack_desktop_term::panel::TerminalPanel;
use hack_desktop_term::pty::PtyOptions;
use hack_desktop_term::terminal::TerminalCore;
use hack_desktop_term::view::{Status as TermStatus, TerminalView};
use hack_desktop_ui::components::glyph_icon;
use hack_desktop_ui::components::{StyledExt as _, Ui, icon};
use hack_desktop_ui::icons::Glyph;
use hack_desktop_ui::panel::{PanelState, TabKind};
use hack_desktop_ui::tokens::{TermPalette, panel as tok, radius, size, space, text};

use crate::service_view::ServiceTab;
use crate::view::HackApp;

/// Lines of history the Logs tab asks for when it opens.
const LOG_TAIL: &str = "500";
/// Scrollback of a file-backed Logs tab (fixtures, notes).
const NOTE_SCROLLBACK: usize = 1_000;
/// The panel never gets smaller than its handle and strip plus a few rows.
const MIN_OPEN: f32 = 0.12;

/// One instance's panel.
pub struct ProjectPanel {
    /// Owns every tab's session; drawn embedded (active terminal only).
    pub sessions: Entity<TerminalPanel>,
    pub state: PanelState,
    pub menu: Menu,
    menu_anchor: MenuAnchor,
    /// The checkout and exact backend target this panel's sessions use.
    origin: Option<RuntimeTarget>,
    checkout: Option<(String, bool)>,
    logs_target_changed: bool,
    /// Whether the instance was running when last drawn.
    was_active: bool,
    /// Whether the Logs session follows (`hack logs` without
    /// `--no-follow`). A running instance whose Logs tab does not follow is
    /// given a following one; a following stream that fails is not
    /// restarted in a loop. Stopping the instance clears it, so the next
    /// start follows again.
    logs_follow: bool,
    logs_scope: Option<ScopedLogs>,
    /// The drawer's own service filter (its pills): `None` shows every
    /// service. A service pane's scope, when set, wins.
    logs_filter: Option<String>,
}

impl ProjectPanel {
    /// The service the Logs stream is limited to, if any.
    fn logs_service(&self) -> Option<&str> {
        self.logs_scope
            .as_ref()
            .map(|scope| scope.service.as_str())
            .or(self.logs_filter.as_deref())
    }
}

struct ScopedLogs {
    /// The service route where the user requested the terminal view.
    route: Option<String>,
    /// The filter can name a different service in that same instance.
    service: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuAnchor {
    Plus,
    More,
}

/// The new-tab menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Menu {
    Closed,
    Main,
    /// "Host shell with env…": overlay and scope choices.
    Env,
}

/// What a click in the new-tab menu opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewTab {
    Logs,
    Container(String),
    Host,
    HostWithEnv {
        overlay: String,
        scope: String,
        is_default: bool,
    },
}

/// Every panel of the window, by instance.
#[derive(Default)]
pub struct Panels {
    pub by_key: HashMap<InstanceKey, ProjectPanel>,
    pub(crate) command: crate::command_control::Drawer,
    look: Option<GhosttyLook>,
    /// The handle is being dragged.
    pub dragging: bool,
    /// Why the last tab could not start, shown in the strip until the next
    /// tab starts.
    pub error: Option<String>,
    /// Panels of a previous Hack CLI: their tabs are closed, and they are
    /// kept so app quit still hurries and awaits those teardowns.
    retired: Vec<Entity<TerminalPanel>>,
}

impl Panels {
    pub fn maximized(&self, key: &InstanceKey) -> bool {
        self.by_key
            .get(key)
            .is_some_and(|p| p.state == PanelState::Maximized)
    }
}

fn tab_kind(kind: &SessionKind) -> TabKind {
    match kind {
        SessionKind::Logs => TabKind::Logs,
        SessionKind::Command { label, .. } => TabKind::Command {
            label: label.clone(),
        },
        SessionKind::ContainerShell { service, shell } => TabKind::ContainerShell {
            service: service.clone(),
            shell: shell.clone(),
        },
        SessionKind::HostShell { shell } => TabKind::HostShell {
            shell: shell.clone(),
        },
        SessionKind::HostShellWithEnv {
            shell,
            overlay,
            scope,
            is_default,
        } => TabKind::HostShellWithEnv {
            shell: shell.clone(),
            overlay: overlay.clone(),
            scope: scope.clone(),
            is_default: *is_default,
        },
    }
}

/// Prepare every attempt of a CLI plan as the core prepares a CLI call:
/// select the instance's backend, and give the CLI a `PATH` with only
/// absolute entries (`path` is the app's own). An empty or relative entry
/// would resolve against the checkout, where a file such as `.hack/docker`
/// could stand in for a tool the CLI runs. A plain host shell is not a CLI
/// tab and keeps the user's `PATH` as it is.
fn for_cli(mut plan: SessionPlan, native: bool, path: Option<&std::ffi::OsStr>) -> SessionPlan {
    let backend = if native { "native" } else { "compose" };
    let path = hack_desktop_core::runner::sanitize_path(path.unwrap_or_default());
    for attempt in &mut plan.attempts {
        let env = &mut attempt.options.env;
        env.push(("HACK_RUNTIME_BACKEND".into(), backend.into()));
        env.push(("PATH".into(), path.clone()));
    }
    plan
}

/// The checkout a CLI tab runs in, validated as the app validates a root
/// before an action (`source::trusted_root`), as its canonical path. The CLI
/// finds the project by walking up from its working directory, so a
/// checkout that lost its project marker, or that another user can change,
/// could make `hack exec` or `hack host shell` act on a different project
/// than the tab says. A plain host shell is not a CLI tab.
fn cli_root(root: &Path) -> Result<PathBuf, String> {
    hack_desktop_core::source::trusted_root(root).map_err(|e| match e {
        hack_desktop_core::source::SourceError::Cli { message, .. } => message,
        other => format!("{other:?}"),
    })
}

/// `--branch <b>` for a branch instance, as validated names.
fn branch_args(branch: Option<&str>) -> Result<Vec<OsString>, String> {
    match branch {
        None => Ok(vec![]),
        Some(b) => {
            let name = Name::new(b).map_err(|e| format!("branch {b:?}: {}", e.0))?;
            Ok(vec!["--branch".into(), name.as_str().into()])
        }
    }
}

/// The Logs tab: `hack logs` on an app-owned PTY, so it prints exactly what
/// it prints in a terminal (colours included), read-only.
#[cfg(test)]
pub fn logs_plan(
    hack: &Path,
    root: &Path,
    branch: Option<&str>,
    follow: bool,
) -> Result<SessionPlan, String> {
    logs_plan_for_service(hack, root, branch, follow, None)
}

fn logs_plan_for_service(
    hack: &Path,
    root: &Path,
    branch: Option<&str>,
    follow: bool,
    service: Option<&str>,
) -> Result<SessionPlan, String> {
    let mut options = PtyOptions::new(hack);
    options.env = launch::terminal_identity("xterm-256color");
    options.cwd = Some(root.to_owned());
    let mut args: Vec<OsString> = vec!["logs".into()];
    args.extend(branch_args(branch)?);
    if !follow {
        args.push("--no-follow".into());
    }
    args.extend(["--tail".into(), LOG_TAIL.into()]);
    // The CLI's own styling: coloured service names, dim timestamps, levels.
    // Without it only what each service prints itself is coloured.
    args.push("--pretty".into());
    if let Some(service) = service {
        let name = Name::new(service).map_err(|e| e.0)?;
        args.push(name.as_str().into());
    }
    options.args = args;
    Ok(SessionPlan {
        attempts: vec![Launch {
            kind: SessionKind::Logs,
            options,
        }],
    })
}

/// A shell in a service container: `hack exec [--branch b] <service> --
/// bash`, then `sh`.
pub fn container_plan(
    hack: &Path,
    root: &Path,
    branch: Option<&str>,
    service: &str,
) -> Result<SessionPlan, String> {
    let name = Name::new(service).map_err(|e| format!("service {service:?}: {}", e.0))?;
    let mut plan = launch::container_shell(
        &HackCli {
            program: hack.to_owned(),
            project_root: root.to_owned(),
        },
        &name,
    );
    let extra = branch_args(branch)?;
    for attempt in &mut plan.attempts {
        // After the subcommand: `exec --branch <b> <service> -- <shell>`.
        for (i, arg) in extra.iter().enumerate() {
            attempt.options.args.insert(1 + i, arg.clone());
        }
    }
    Ok(plan)
}

fn bind_compose_project(mut plan: SessionPlan, expected: Option<&str>) -> SessionPlan {
    if let Some(expected) = expected {
        let flag = OsString::from(format!("--expect-compose-project={expected}"));
        for attempt in &mut plan.attempts {
            attempt.options.args.insert(1, flag.clone());
        }
    }
    plan
}

/// A host shell with an env overlay: the CLI injects the values.
pub fn host_env_plan(
    hack: &Path,
    root: &Path,
    overlay: &str,
    scope: &str,
    is_default: bool,
) -> Result<SessionPlan, String> {
    let overlay = Name::new(overlay).map_err(|e| format!("overlay {overlay:?}: {}", e.0))?;
    let scope = Name::new(scope).map_err(|e| format!("scope {scope:?}: {}", e.0))?;
    Ok(launch::host_shell_with_env(
        &HackCli {
            program: hack.to_owned(),
            project_root: root.to_owned(),
        },
        &LoginShell::detect(),
        &overlay,
        &scope,
        is_default,
        TermChoice::default(),
    ))
}

/// "Host shell with env…" choices: each overlay × each scope, names only.
/// The overlays are the project's default and the effective one; with no
/// named overlay (only `hack.env.default.yaml`), the base environment
/// (`--env base`). The badge warns unless the overlay is the default.
pub fn env_choices(
    selection: &hack_desktop_core::env::EnvSelection,
    scopes: &[String],
    selected_scope: Option<&str>,
) -> Result<Vec<(String, NewTab)>, String> {
    let mut overlays = selection.overlays();
    let base_only = overlays.is_empty();
    if base_only {
        overlays.push("base".into());
    }
    let mut scopes = scopes.to_vec();
    if scopes.is_empty() {
        scopes.extend(selected_scope.map(str::to_owned));
    }
    if scopes.is_empty() {
        return Err("No env scope reported".into());
    }
    let mut out = Vec::new();
    for overlay in &overlays {
        for scope in &scopes {
            out.push((
                format!("env {overlay} · {scope}"),
                NewTab::HostWithEnv {
                    overlay: overlay.clone(),
                    scope: scope.clone(),
                    is_default: base_only || selection.default.as_deref() == Some(overlay.as_str()),
                },
            ));
        }
    }
    Ok(out)
}

/// A read-only tab showing `text` (fixtures, and notes such as "native
/// projects have no log stream here"). It has ended, like a log stream that
/// reached its end, so a click on the Logs tab starts it again.
fn note_core(text: &str) -> std::io::Result<TerminalCore> {
    // In memory: no file is written, so nothing in a shared temp folder
    // can be swapped for a link to another file.
    TerminalCore::note(text, NOTE_SCROLLBACK)
}

#[cfg(feature = "screenshots")]
fn service_fixture_look(dark: bool) -> GhosttyLook {
    use hack_desktop_term::color::Rgb;

    let mut look = GhosttyLook {
        background: Rgb::from_hex(if dark { "0d1117" } else { "ffffff" }),
        foreground: Rgb::from_hex(if dark { "e6edf3" } else { "171717" }),
        padding_x: Some((12., 12.)),
        padding_y: Some((10., 10.)),
        ..Default::default()
    };
    look.palette.insert(
        2,
        if dark {
            Rgb::new(63, 185, 80)
        } else {
            Rgb::new(0, 119, 0)
        },
    );
    look
}

/// A private checkout and a fake Hack CLI that opens an interactive PTY
/// and exits after one input line.
#[cfg(feature = "screenshots")]
pub(crate) struct ServiceShellFixture(PathBuf);

#[cfg(feature = "screenshots")]
impl ServiceShellFixture {
    pub(crate) fn new() -> Self {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        let root = std::env::temp_dir().join(format!("hack-service-shell-{}", std::process::id()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .expect("create private shell fixture");
        let fixture = Self(root);
        std::fs::create_dir(fixture.0.join(".hack")).unwrap();
        std::fs::write(fixture.0.join(".hack/docker-compose.yml"), "services: {}\n").unwrap();
        let cli = fixture.0.join("hack");
        std::fs::write(
            &cli,
            concat!(
                "#!/bin/sh\n[ \"$1\" = exec ] || exit 0\n",
                "printf '\\033[32m/app\\033[0m # '\n",
                "IFS= read -r line\n",
            ),
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        fixture
    }

    pub(crate) fn install(
        &self,
        app: &mut HackApp,
        fixture: hack_desktop_core::fixtures::Fixture,
        cx: &App,
    ) {
        use hack_desktop_core::runner::CliRunner;
        use hack_desktop_core::source::LiveSource;
        use hack_desktop_core::viewmodel::Event;

        let key = app
            .model
            .selected_key()
            .expect("select the shell fixture first");
        let mut snapshot = hack_desktop_core::fixtures::snapshot(fixture).unwrap();
        let row = snapshot
            .projects
            .projects
            .iter_mut()
            .find(|row| row.name == key.project)
            .unwrap();
        let root = Some(self.0.to_str().unwrap().to_owned());
        if let Some(branch) = key.branch {
            let instance = row
                .branch_runtime
                .iter_mut()
                .find(|b| b.branch == branch)
                .unwrap();
            instance.owner = Some(root);
        } else {
            row.repo_root = root;
        }
        app.model.apply(Event::Refreshed(Ok(snapshot)));
        app.source =
            std::sync::Arc::new(LiveSource::new(CliRunner::new(self.0.join("hack")), None));
        app.panels.look = Some(service_fixture_look(
            app.ui(cx).p.mode == hack_desktop_ui::tokens::Mode::Dark,
        ));
    }

    /// Wait for the fixture line and session state together. Leave the
    /// entity update before asserting so a failed fixture can shut down.
    pub(crate) fn wait_for(
        shell: &Entity<TerminalView>,
        line: &str,
        expects_exit: bool,
        cx: &mut App,
    ) {
        use std::time::{Duration, Instant};

        let result = shell.update(cx, |shell, cx| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let wait = deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(50));
                shell.settle(wait, wait, cx);
                let ended = matches!(shell.status(), TermStatus::Ended(_));
                let frame = shell
                    .emulator()
                    .frame()
                    .map_err(|error| error.to_string())?;
                let visible =
                    (0..frame.rows.len()).any(|row| frame.row_text(row).trim_end() == line);
                if ended == expects_exit && visible {
                    return Ok(());
                }
                if ended || wait.is_zero() {
                    return Err(format!(
                        "expected {line:?}, got {:?} with first row {:?}",
                        shell.status(),
                        frame.row_text(0)
                    ));
                }
            }
        });
        result.expect("observe shell fixture");
    }

    pub(crate) fn exit(shell: &Entity<TerminalView>, cx: &mut App) {
        Self::wait_for(shell, "/app #", false, cx);
        shell.update(cx, |shell, cx| shell.type_text("exit", cx));
        // Observe the PTY echo before Enter can close the process.
        Self::wait_for(shell, "/app # exit", false, cx);
        shell.update(cx, |shell, cx| shell.type_text("\n", cx));
        Self::wait_for(shell, "/app # exit", true, cx);
    }
}

#[cfg(feature = "screenshots")]
impl Drop for ServiceShellFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn logs_should_follow(detail: &DetailView, service: Option<&str>) -> bool {
    service.map_or_else(
        || detail.state.is_active(),
        |service| {
            detail
                .services
                .iter()
                .any(|row| row.name == service && row.running)
        },
    )
}

impl HackApp {
    /// Shared embedded Ghostty panel. The host supplies the chrome.
    pub(crate) fn embedded_terminal(cx: &mut Context<Self>) -> Entity<TerminalPanel> {
        let sessions = cx.new(|cx| {
            let mut panel = TerminalPanel::new(cx);
            panel.set_embedded(true, cx);
            panel
        });
        cx.observe(&sessions, |_, _, cx| cx.notify()).detach();
        sessions
    }

    fn instance_root(&self) -> Option<(PathBuf, bool, Option<String>)> {
        let target = self.model.selected_runtime_target()?;
        Some((
            PathBuf::from(target.root),
            target.native,
            self.model.selected_key()?.branch,
        ))
    }

    /// End stale sessions even when their drawer is not currently selected.
    pub(crate) fn reconcile_terminal_targets(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (key, panel) in &mut self.panels.by_key {
            let checkout = self.model.instance_checkout(key);
            let origin = self.model.runtime_target(key);
            let checkout_changed = checkout.is_some() && panel.checkout != checkout;
            if !checkout_changed && panel.origin == origin {
                continue;
            }
            if checkout.is_some() {
                panel.checkout = checkout;
            }
            panel.origin = origin;
            panel.logs_follow = false;
            panel.logs_target_changed = true;
            panel.menu = Menu::Closed;
            panel.sessions.update(cx, |session, cx| {
                for (i, kind) in session.kinds(cx).into_iter().enumerate().rev() {
                    if checkout_changed || matches!(kind, SessionKind::ContainerShell { .. }) {
                        session.close_in_place(i, window, cx);
                    } else if kind == SessionKind::Logs {
                        if let Ok(core) = note_core("Logs target changed.\r\n") {
                            let replacement = cx.new(|cx| TerminalView::from_core(core, cx));
                            session.replace_in_place(i, replacement, window, cx);
                        } else {
                            session.close_in_place(i, window, cx);
                        }
                    }
                }
            });
        }
    }

    /// End every tab in every panel and drop the panels: they ran the
    /// previous Hack CLI. Each instance's panel starts again when shown.
    pub(crate) fn close_all_terminals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_command_drawer(window, cx);
        self.setup_command_check = None;
        for panel in self.panels.by_key.values() {
            panel.sessions.update(cx, |s, cx| {
                for i in (0..s.tab_count()).rev() {
                    s.close(i, window, cx);
                }
            });
        }
        // Keep the panels: each owns its closed tabs' pending teardowns and
        // the quit handler that awaits them.
        let retired: Vec<_> = self
            .panels
            .by_key
            .drain()
            .map(|(_, p)| p.sessions)
            .collect();
        self.panels.retired.extend(retired);
        self.panels.error = None;
    }

    /// Create the selected instance's panel (with its Logs tab) the first
    /// time it is shown.
    pub(crate) fn ensure_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.model.detail() else {
            return;
        };
        if self.panels.by_key.contains_key(&d.key) {
            return;
        }
        let sessions = Self::embedded_terminal(cx);
        self.panels.by_key.insert(
            d.key.clone(),
            ProjectPanel {
                sessions,
                state: PanelState::half(),
                menu: Menu::Closed,
                menu_anchor: MenuAnchor::Plus,
                origin: self.model.selected_runtime_target(),
                checkout: self.model.instance_checkout(&d.key),
                logs_target_changed: false,
                was_active: d.state.is_active(),
                logs_follow: false,
                logs_scope: None,
                logs_filter: None,
            },
        );
        self.open_tab(&d, NewTab::Logs, window, cx);
        if matches!(self.tab, 1 | crate::config_view::TAB) {
            self.set_state(&d.key, PanelState::Collapsed, cx);
        }
    }

    /// Reopen Logs after a target change, or follow once a copy starts.
    fn reconcile_panel(&mut self, d: &DetailView, window: &mut Window, cx: &mut Context<Self>) {
        let route = self.selected_service().map(str::to_owned);
        let Some(panel) = self.panels.by_key.get_mut(&d.key) else {
            return;
        };
        let reset_scope = panel.logs_scope.as_ref().is_some_and(|scope| {
            scope.route.is_none()
                || scope.route != route
                || !d.services.iter().any(|row| row.name == scope.service)
        });
        if reset_scope {
            panel.logs_scope = None;
        }
        // A filtered service that is no longer defined: show every service.
        let reset_filter = panel
            .logs_filter
            .as_ref()
            .is_some_and(|service| !d.services.iter().any(|row| &row.name == service));
        if reset_filter {
            panel.logs_filter = None;
        }
        let reset_scope = reset_scope || reset_filter;
        let active = logs_should_follow(d, panel.logs_service());
        if panel.was_active && !active {
            // Stopped: whatever stream it had is over; follow on next start.
            panel.logs_follow = false;
        }
        panel.was_active = active;
        if panel.sessions.read(cx).tab_count() == 0
            || panel.logs_target_changed
            || reset_scope
            || (active && !panel.logs_follow)
        {
            self.start_tab(d, NewTab::Logs, true, window, cx);
        }
    }

    pub(crate) fn terminal_look(&mut self, cx: &App) -> GhosttyLook {
        use gpui_kit::component::ActiveTheme as _;
        self.panels
            .look
            .get_or_insert_with(|| {
                GhosttyLook::load(&ConfigEnv::from_process(), cx.theme().is_dark())
            })
            .clone()
    }

    /// Keep the native evidence independent of machine-local Ghostty settings.
    #[cfg(feature = "screenshots")]
    pub(crate) fn use_default_terminal_look(&mut self) {
        self.panels.look = Some(GhosttyLook::default());
    }

    fn panel_logs_follow(&self, detail: &DetailView) -> bool {
        logs_should_follow(
            detail,
            self.panels
                .by_key
                .get(&detail.key)
                .and_then(ProjectPanel::logs_service),
        )
    }

    /// A drawer pill: limit the Logs stream to one service, or `None` for
    /// all. Restarts the stream (`hack logs [<service>]`) and shows it.
    pub(crate) fn set_logs_filter(
        &mut self,
        service: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.model.detail() else {
            return;
        };
        let Some(panel) = self.panels.by_key.get_mut(&detail.key) else {
            return;
        };
        if panel.logs_filter == service && panel.logs_scope.is_none() {
            return;
        }
        panel.logs_scope = None;
        panel.logs_filter = service;
        panel.was_active = logs_should_follow(&detail, panel.logs_service());
        self.open_tab(&detail, NewTab::Logs, window, cx);
    }

    /// The drawer's Pause: stop scrolling to new lines (the stream keeps
    /// reading), or follow again.
    pub(crate) fn toggle_logs_follow(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self
            .selected_panel()
            .and_then(|panel| panel.sessions.read(cx).tab(0).cloned())
        else {
            return;
        };
        view.update(cx, |view, cx| {
            let follow = view.follow();
            view.set_follow(!follow, cx);
        });
        cx.notify();
    }

    /// Pills (All, then each service) and Pause, over the Logs tab of a
    /// project's drawer. Find stays on ⌘F / Ctrl+Shift+F and the strip.
    fn logs_bar(
        &self,
        d: &DetailView,
        panel: &ProjectPanel,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let sessions = panel.sessions.read(cx);
        let logs = sessions.tab(0)?.read(cx);
        if sessions.active_index() != Some(0)
            || *logs.kind() != SessionKind::Logs
            || panel.state == PanelState::Collapsed
            || self.model.selected_row().is_some_and(|row| row.is_native())
            || d.services.is_empty()
        {
            return None;
        }
        let following = logs.follow();
        let p = ui.p;
        let selected = panel.logs_service().map(str::to_owned);
        let pill = |id: (&'static str, usize), label: String, sel: bool| {
            div()
                .id(id)
                .flex_none()
                .h(px(22.))
                .px(space::S4)
                .flex()
                .items_center()
                .gap(space::S2)
                .rounded(radius::CONTROL)
                .cursor_pointer()
                .type_step(if sel { text::SMALL_STRONG } else { text::SMALL })
                .text_color(if sel {
                    p.text_primary
                } else {
                    p.text_secondary
                })
                .when(sel, |d| d.bg(p.selection))
                .when(!sel, |d| d.hover(move |d| d.bg(p.surface_1)))
                .child(label)
        };
        let mut pills = div()
            .flex()
            .items_center()
            .gap(space::S1)
            .min_w_0()
            .overflow_hidden()
            .child(
                pill(("logs-pill", 0), "All".into(), selected.is_none())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.set_logs_filter(None, window, cx);
                    }))
                    .test_support(),
            );
        for (i, service) in d.services.iter().enumerate() {
            let name = service.name.clone();
            let sel = selected.as_deref() == Some(name.as_str());
            pills = pills.child(
                pill(("logs-pill", i + 1), name.clone(), sel)
                    .child(
                        div()
                            .size(px(6.))
                            .flex_none()
                            .rounded_full()
                            .bg(service_hue(&name)),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_logs_filter(Some(name.clone()), window, cx);
                    }))
                    .test_support(),
            );
        }
        let pause = div()
            .id("logs-pause")
            .flex_none()
            .h(px(22.))
            .px(space::S4)
            .flex()
            .items_center()
            .gap(space::S2)
            .rounded(radius::CONTROL)
            .hairline(p.border)
            .cursor_pointer()
            .hover(move |d| d.bg(p.surface_1))
            .type_step(text::SMALL)
            .text_color(p.text_secondary)
            .child(icon(
                if following { Glyph::Pause } else { Glyph::Play },
                px(12.),
                p.text_secondary,
            ))
            .child(if following { "Pause" } else { "Resume" })
            .on_click(cx.listener(|this, _, _, cx| this.toggle_logs_follow(cx)))
            .test_support();
        Some(
            div()
                .h(px(30.))
                .flex_none()
                .flex()
                .items_center()
                .gap(space::S4)
                .px(space::S4)
                .bg(TermPalette::for_mode(p.mode).bg)
                .hairline_b(p.border)
                .child(pills.flex_1())
                .child(pause)
                .into_any_element(),
        )
    }

    /// Mark scoped Logs for replacement even if their instance is hidden
    /// while navigating away. The next draw restores the instance stream.
    pub(crate) fn leave_terminal_log_scope(&mut self) {
        for panel in self.panels.by_key.values_mut() {
            if let Some(scope) = &mut panel.logs_scope {
                scope.route = None;
            }
        }
    }

    pub(crate) fn reconcile_selected_service_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_service().is_some()
            && let Some(detail) = self.model.detail()
        {
            self.reconcile_panel(&detail, window, cx);
        }
    }

    pub(crate) fn open_service_shell(
        &mut self,
        service: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.model.detail() else {
            return;
        };
        self.ensure_panel(window, cx);
        self.reconcile_panel(&detail, window, cx);
        let Some(panel) = self.panels.by_key.get(&detail.key) else {
            return;
        };
        let sessions = panel.sessions.read(cx);
        let existing = (0..sessions.tab_count()).find(|&index| {
            sessions.tab(index).is_some_and(|tab| {
                let view = tab.read(cx);
                matches!(view.kind(), SessionKind::ContainerShell { service: current, .. } if current == service)
                    && matches!(view.status(), TermStatus::Running)
            })
        });
        if let Some(index) = existing {
            if panel.state == PanelState::Collapsed {
                self.set_state(&detail.key, PanelState::half(), cx);
            }
            let sessions = self.panels.by_key[&detail.key].sessions.clone();
            sessions.update(cx, |panel, cx| panel.activate(index, window, cx));
        } else if detail.shells.iter().any(|name| name == service) {
            self.open_tab(&detail, NewTab::Container(service.to_owned()), window, cx);
        } else {
            self.panels.error = Some(format!("A shell in {service} needs a running service"));
        }
    }

    pub(crate) fn open_service_logs_in_terminal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(route) = self.selected_service().map(str::to_owned) else {
            return;
        };
        let Some(detail) = self.model.detail() else {
            return;
        };
        self.service_pane.menu = None;
        self.service_pane.tab = ServiceTab::Terminal;
        self.logs.close();
        self.ensure_panel(window, cx);
        self.reconcile_panel(&detail, window, cx);
        let Some(panel) = self.panels.by_key.get_mut(&detail.key) else {
            return;
        };
        panel.logs_scope = self.logs.model.service.clone().map(|service| ScopedLogs {
            route: Some(route),
            service,
        });
        panel.was_active = logs_should_follow(&detail, panel.logs_service());
        self.open_tab(&detail, NewTab::Logs, window, cx);
    }

    pub(crate) fn terminal_new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_service().is_some() && self.service_pane.tab == ServiceTab::Logs {
            self.open_service_logs_in_terminal(window, cx);
        } else if self.selected_service().is_none() || self.service_pane.tab == ServiceTab::Terminal
        {
            self.open_menu(Menu::Main, cx);
        }
    }

    fn core_for(&self, d: &DetailView, tab: &NewTab) -> Result<TerminalCore, String> {
        if !d.runtime_addressable && matches!(tab, NewTab::Logs | NewTab::Container(_)) {
            return Err(d.note.clone().unwrap_or_else(|| {
                "The displayed runtime has no current checkout or Compose target.".into()
            }));
        }
        // `cli_root` validates the checkout a CLI tab runs in; see there.
        let hack = self.source.hack_program();
        let root = self.instance_root();
        let expected = self
            .model
            .runtime_target(&d.key)
            .and_then(|target| target.compose_project);
        let io = |e: std::io::Error| e.to_string();
        match tab {
            NewTab::Logs => match (&hack, &root) {
                (_, Some((_, true, _))) => note_core(&format!(
                    "{}\r\n",
                    hack_desktop_core::source::NATIVE_LOGS_NOTE.replace('\n', "\r\n")
                ))
                .map_err(io),
                (Some(hack), Some((root, false, branch))) => TerminalCore::session(for_cli(
                    bind_compose_project(
                        logs_plan_for_service(
                            hack,
                            &cli_root(root)?,
                            branch.as_deref(),
                            self.panel_logs_follow(d),
                            self.panels
                                .by_key
                                .get(&d.key)
                                .and_then(ProjectPanel::logs_service),
                        )?,
                        expected.as_deref(),
                    ),
                    false,
                    std::env::var_os("PATH").as_deref(),
                ))
                .map_err(io),
                // Fixtures: the fixture's log lines, as a service prints them.
                _ if !self.live => note_core(&self.fixture_log_text()).map_err(io),
                (None, _) => {
                    note_core("The hack CLI was not found, so logs cannot be read.\r\n").map_err(io)
                }
                (_, None) => {
                    note_core("This instance has no checkout the app can read logs from.\r\n")
                        .map_err(io)
                }
            },
            NewTab::Container(service) => {
                let (Some(hack), Some((root, native, branch))) = (&hack, &root) else {
                    return Err("A shell in a service needs the hack CLI.".into());
                };
                TerminalCore::session(for_cli(
                    bind_compose_project(
                        container_plan(hack, &cli_root(root)?, branch.as_deref(), service)?,
                        expected.as_deref(),
                    ),
                    *native,
                    std::env::var_os("PATH").as_deref(),
                ))
                .map_err(io)
            }
            NewTab::Host => {
                let root = self
                    .model
                    .instance_checkout(&d.key)
                    .map(|(root, _)| PathBuf::from(root))
                    .filter(|r| r.is_dir())
                    .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
                    .ok_or("No folder to start the shell in")?;
                TerminalCore::session(launch::host_shell(
                    &root,
                    &LoginShell::detect(),
                    TermChoice::default(),
                ))
                .map_err(io)
            }
            NewTab::HostWithEnv {
                overlay,
                scope,
                is_default,
            } => {
                let hack = hack
                    .as_deref()
                    .ok_or("A host shell with env needs the hack CLI.")?;
                let (root, native) = self
                    .model
                    .instance_checkout(&d.key)
                    .ok_or("A host shell with env needs a verified checkout.")?;
                TerminalCore::session(for_cli(
                    host_env_plan(
                        hack,
                        &cli_root(Path::new(&root))?,
                        overlay,
                        scope,
                        *is_default,
                    )?,
                    native,
                    std::env::var_os("PATH").as_deref(),
                ))
                .map_err(io)
            }
        }
    }

    /// Fixture log lines as `hack logs --pretty` prints them (fixtures
    /// only): dim time, level tag, the service in its hashed colour, and the
    /// message in red or yellow for errors and warnings.
    fn fixture_log_text(&self) -> String {
        let mut entries: Vec<(String, String, String, String)> =
            hack_desktop_core::fixtures::log_tail(hack_desktop_core::fixtures::Fixture::Running)
                .into_iter()
                .map(|e| {
                    (
                        e.timestamp.unwrap_or_default(),
                        e.level.unwrap_or_default(),
                        e.service.unwrap_or_default(),
                        e.message,
                    )
                })
                .collect();
        // The CLI also reads logfmt and plain-text levels; show one of each.
        entries.push((
            "09:00:02".into(),
            "warn".into(),
            "worker".into(),
            "queue is slow, 42 jobs waiting".into(),
        ));
        entries.push((
            "09:00:03".into(),
            "error".into(),
            "api".into(),
            "payment provider timed out after 30s".into(),
        ));
        let mut out = String::new();
        for (time, level, service, message) in entries {
            let (tag, colour, msg) = match level.as_str() {
                "error" | "fatal" => ("ERROR", "31", format!("\x1b[31m{message}\x1b[0m")),
                "warn" | "warning" => ("WARN", "33", format!("\x1b[33m{message}\x1b[0m")),
                "debug" => ("DEBUG", "2", message),
                _ => ("INFO", "36", message),
            };
            out.push_str(&format!(
                "\x1b[2m[{time}]\x1b[0m \x1b[2m[\x1b[0m\x1b[{colour}m{tag}\x1b[0m\x1b[2m]\x1b[0m \
                 \x1b[2m[\x1b[0m\x1b[1m\x1b[38;5;{}m{service}\x1b[0m\x1b[2m]\x1b[0m {msg}\r\n",
                service_palette_index(&service)
            ));
        }
        out
    }

    /// Open a tab in the selected instance's panel and show it.
    pub(crate) fn open_tab(
        &mut self,
        d: &DetailView,
        tab: NewTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_tab(d, tab, false, window, cx);
    }

    /// Open a tab. `quiet`: work the user did not ask for (a Logs stream
    /// restarted in the background); it replaces the tab in place and never
    /// changes the active tab, focus, the menu or a collapsed panel.
    fn start_tab(
        &mut self,
        d: &DetailView,
        tab: NewTab,
        quiet: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let core = self.core_for(d, &tab);
        let follow = self.panel_logs_follow(d);
        let look = self.terminal_look(cx);
        let Some(panel) = self.panels.by_key.get_mut(&d.key) else {
            return;
        };
        if tab == NewTab::Logs {
            // Recorded whether or not the stream starts: a failed start is
            // shown and retried by a click on the tab or the next start,
            // never on every frame.
            panel.logs_follow = follow;
            panel.logs_target_changed = false;
        }
        if !quiet {
            panel.menu = Menu::Closed;
            if panel.state == PanelState::Collapsed {
                panel.state = PanelState::half();
            }
        }
        let sessions = panel.sessions.clone();
        let core = match core {
            Ok(core) => {
                self.panels.error = None;
                core
            }
            // The Logs tab always exists: when its stream cannot start, it
            // says why, and a click on it tries again (its note has ended).
            Err(why) if tab == NewTab::Logs => {
                let note =
                    format!("Logs could not start: {why}\r\nClick the Logs tab to try again.\r\n");
                match note_core(&note) {
                    Ok(core) => {
                        self.panels.error = Some(why);
                        core
                    }
                    Err(e) => {
                        self.panels.error = Some(format!("{why} ({e})"));
                        cx.notify();
                        return;
                    }
                }
            }
            Err(why) => {
                self.panels.error = Some(why);
                cx.notify();
                return;
            }
        };
        let view = cx.new(|cx| {
            let mut v = TerminalView::from_core(core, cx);
            v.set_look(look, cx);
            v
        });
        let logs_index = if tab == NewTab::Logs {
            sessions
                .read(cx)
                .kinds(cx)
                .iter()
                .position(|kind| *kind == SessionKind::Logs)
        } else {
            None
        };
        if let Some(index) = logs_index {
            if quiet {
                sessions.update(cx, |p, cx| p.replace_in_place(index, view, window, cx));
            } else {
                sessions.update(cx, |p, cx| p.replace(index, view, window, cx));
            }
        } else if quiet {
            sessions.update(cx, |p, cx| p.add_tab_in_place(view, cx));
        } else {
            sessions.update(cx, |p, cx| p.add_tab(view, window, cx));
        }
        cx.notify();
    }

    pub(crate) fn show_instance_terminal_logs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.model.detail() else {
            return;
        };
        if self.panels.by_key.contains_key(&detail.key) {
            self.reconcile_panel(&detail, window, cx);
            self.open_tab(&detail, NewTab::Logs, window, cx);
        } else {
            self.ensure_panel(window, cx);
        }
    }

    /// Restart the Logs tab when its stream has ended (a project that was
    /// stopped and now runs, or a stream that exited).
    pub(crate) fn refresh_logs_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.model.detail() else {
            return;
        };
        let Some(panel) = self.panels.by_key.get(&d.key) else {
            return;
        };
        let ended = panel
            .sessions
            .read(cx)
            .tab(0)
            .is_some_and(|v| matches!(v.read(cx).status(), TermStatus::Ended(_)));
        if ended {
            self.open_tab(&d, NewTab::Logs, window, cx);
        }
    }

    /// Pump every open terminal until it is quiet (offscreen renders).
    #[cfg(feature = "screenshots")]
    pub(crate) fn settle_terminals(&mut self, cx: &mut Context<Self>) {
        let views: Vec<Entity<TerminalView>> = self
            .panels
            .by_key
            .values()
            .flat_map(|p| {
                let s = p.sessions.read(cx);
                (0..s.tab_count())
                    .filter_map(|i| s.tab(i).cloned())
                    .collect::<Vec<_>>()
            })
            .collect();
        for v in views {
            v.update(cx, |v, cx| {
                v.settle(
                    std::time::Duration::from_millis(150),
                    std::time::Duration::from_secs(3),
                    cx,
                );
            });
        }
    }

    fn set_state(&mut self, key: &InstanceKey, state: PanelState, cx: &mut Context<Self>) {
        if let Some(p) = self.panels.by_key.get_mut(key) {
            p.state = state;
            p.menu = Menu::Closed;
            cx.notify();
        }
    }

    pub(crate) fn collapse_detail_terminal(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.model.selected_key() {
            self.set_state(&key, PanelState::Collapsed, cx);
        }
    }

    pub(crate) fn toggle_visible_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_service().is_some() && self.service_pane.tab != ServiceTab::Terminal {
            self.set_service_tab(ServiceTab::Terminal, window, cx);
        } else {
            self.toggle_panel(cx);
            if self.selected_service().is_some()
                && let Some(panel) = self.selected_panel()
            {
                if panel.state == PanelState::Collapsed {
                    self.service_focus.focus(window, cx);
                } else if let Some(index) = panel.sessions.read(cx).active_index() {
                    panel
                        .sessions
                        .clone()
                        .update(cx, |panel, cx| panel.activate(index, window, cx));
                }
            }
        }
    }

    pub(crate) fn toggle_panel(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.model.selected_key() else {
            return;
        };
        let next = match self.panels.by_key.get(&key).map(|p| p.state) {
            Some(PanelState::Collapsed) => PanelState::half(),
            Some(_) => PanelState::Collapsed,
            None => return,
        };
        self.set_state(&key, next, cx);
    }

    pub(crate) fn toggle_maximize(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.model.selected_key() else {
            return;
        };
        let next = match self.panels.by_key.get(&key).map(|p| p.state) {
            Some(PanelState::Maximized) => PanelState::half(),
            Some(_) => PanelState::Maximized,
            None => return,
        };
        self.set_state(&key, next, cx);
    }

    pub(crate) fn open_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        self.open_menu_at(menu, MenuAnchor::Plus, cx);
    }

    fn open_menu_at(&mut self, menu: Menu, anchor: MenuAnchor, cx: &mut Context<Self>) {
        // The user chose to open a tab. Automatic tabs (the Logs tab a new
        // panel starts with) go through `open_tab` too and must not count.
        self.user_navigated();
        let Some(key) = self.model.selected_key() else {
            return;
        };
        if menu == Menu::Env {
            // Overlay and scope names come from `hack env list --json`.
            self.read_env(cx);
        }
        if let Some(p) = self.panels.by_key.get_mut(&key) {
            let anchor = if menu == Menu::Env {
                p.menu_anchor
            } else {
                anchor
            };
            p.menu = if p.menu == menu && p.menu_anchor == anchor {
                Menu::Closed
            } else {
                menu
            };
            p.menu_anchor = anchor;
            if p.state == PanelState::Collapsed {
                p.state = PanelState::half();
            }
            cx.notify();
        }
    }

    pub(crate) fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        // The Logs tab (first) is not closable.
        if index == 0 {
            return;
        }
        if let Some(p) = self
            .model
            .selected_key()
            .and_then(|k| self.panels.by_key.get(&k))
        {
            p.sessions
                .clone()
                .update(cx, |s, cx| s.close(index, window, cx));
        }
    }

    pub(crate) fn close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self
            .model
            .selected_key()
            .and_then(|k| self.panels.by_key.get(&k))
            .and_then(|p| p.sessions.read(cx).active_index());
        if let Some(i) = active {
            self.close_tab(i, window, cx);
        }
    }

    pub(crate) fn step_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self
            .model
            .selected_key()
            .and_then(|k| self.panels.by_key.get(&k))
        {
            p.sessions.clone().update(cx, |s, cx| {
                if forward {
                    s.next_tab(window, cx);
                } else {
                    s.prev_tab(window, cx);
                }
            });
        }
    }

    /// Follow the handle while it is dragged: the panel takes the space
    /// below the pointer. Near the top it maximizes; below the strip it
    /// collapses.
    pub(crate) fn drag_to(&mut self, y: f32, window: &Window, cx: &mut Context<Self>) {
        let Some(key) = self.model.selected_key() else {
            return;
        };
        let height = f32::from(window.viewport_size().height);
        let top = f32::from(size::TITLE_BAR);
        let bottom = height - f32::from(size::STATUS_BAR);
        let area = (bottom - top).max(1.);
        let fraction = (bottom - y) / area;
        let strip = (f32::from(tok::HANDLE) + f32::from(tok::STRIP)) / area;
        let state = if y <= top + 24. {
            PanelState::Maximized
        } else if fraction <= strip + 0.02 {
            PanelState::Collapsed
        } else {
            PanelState::Open {
                fraction_milli: (fraction.clamp(MIN_OPEN, 0.95) * 1000.) as u16,
            }
        };
        if let Some(p) = self.panels.by_key.get_mut(&key)
            && p.state != state
        {
            p.state = state;
            cx.notify();
        }
    }

    /// The new-tab menu's entries: a shell in each running service (the
    /// last known list while a refresh is slow or failing), a host shell,
    /// and a host shell with env.
    pub(crate) fn menu_entries(&self, d: &DetailView) -> Vec<(String, Glyph, Option<NewTab>)> {
        let cli = self.source.hack_program().is_some();
        // The last good list while a refresh is slow or failing, never an
        // empty one (DetailView::shells); marked when it may be out of date.
        let mark = if d.shells_stale { " (last known)" } else { "" };
        let mut out: Vec<(String, Glyph, Option<NewTab>)> = d
            .shells
            .iter()
            .map(|name| {
                (
                    format!("Shell in {name}{mark}"),
                    Glyph::Container,
                    cli.then(|| NewTab::Container(name.clone())),
                )
            })
            .collect();
        if !out.is_empty() {
            out.push((String::new(), Glyph::HostShell, None));
        }
        out.push(("Host shell".into(), Glyph::HostShell, Some(NewTab::Host)));
        out
    }

    /// Overlay and scope choices for "Host shell with env…", names only.
    pub(crate) fn env_entries(&self) -> Result<Vec<(String, NewTab)>, String> {
        use hack_desktop_core::env::EnvView;
        if self.source.hack_program().is_none() {
            return Err("Needs the hack CLI".into());
        }
        let report = match &self.env.view {
            EnvView::Report(r) => r,
            EnvView::Loading => return Err("Reading overlays…".into()),
            EnvView::Unreadable => return Err("Could not read env overlays".into()),
        };
        env_choices(
            &report.env_selection.clone().unwrap_or_default(),
            &report.scopes,
            report.selected_scope.as_deref(),
        )
    }

    fn menu(&self, d: &DetailView, menu: Menu, ui: &Ui, cx: &mut Context<Self>) -> AnyElement {
        let p = ui.p;
        let mut m = div()
            .id("term-menu")
            .occlude()
            .w(px(240.))
            .max_h(tok::MENU_MAX_H)
            .overflow_y_scroll()
            .py(space::S2)
            .rounded(radius::PANEL)
            .bg(p.surface)
            .hairline(p.border_strong)
            .shadow_lg()
            .type_step(text::BODY)
            .text_color(p.text_primary);
        let row = |id: SharedString, glyph: Glyph, label: String, enabled: bool| {
            div()
                .id(id)
                .mx(space::S2)
                .h(size::ROW)
                .px(space::S4)
                .flex()
                .items_center()
                .gap(space::S4)
                .rounded(radius::CONTROL)
                .text_color(if enabled {
                    p.text_primary
                } else {
                    p.text_muted
                })
                .when(enabled, |d| {
                    d.cursor_pointer().hover(move |d| d.bg(p.surface_1))
                })
                .child(glyph_icon(glyph, size::ICON, p.text_secondary))
                .child(label)
        };
        match menu {
            Menu::Main | Menu::Closed => {
                for (i, (label, glyph, tab)) in self.menu_entries(d).into_iter().enumerate() {
                    if label.is_empty() {
                        m = m.child(div().my(space::S2).hairline_t(p.border));
                        continue;
                    }
                    let enabled = tab.is_some();
                    let mut r = row(
                        SharedString::from(format!("term-menu-{i}")),
                        glyph,
                        label,
                        enabled,
                    );
                    if let Some(tab) = tab {
                        let d = d.clone();
                        r = r.on_click(cx.listener(move |this, _, window, cx| {
                            this.open_tab(&d, tab.clone(), window, cx);
                        }));
                    }
                    m = m.child(r);
                }
                m = m.child(
                    row(
                        "term-menu-env".into(),
                        Glyph::HostShell,
                        "Host shell with env…".into(),
                        true,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.open_menu(Menu::Env, cx))),
                );
            }
            Menu::Env => match self.env_entries() {
                Ok(entries) => {
                    for (i, (label, tab)) in entries.into_iter().enumerate() {
                        let d = d.clone();
                        m = m.child(
                            row(
                                SharedString::from(format!("term-env-{i}")),
                                Glyph::HostShell,
                                label,
                                true,
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.open_tab(&d, tab.clone(), window, cx);
                                },
                            )),
                        );
                    }
                }
                Err(why) => {
                    m = m.child(row("term-env-none".into(), Glyph::HostShell, why, false));
                }
            },
        }
        m.test_support().into_any_element()
    }

    fn strip(
        &self,
        d: &DetailView,
        panel: &ProjectPanel,
        docked: bool,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut t = TermPalette::for_mode(ui.p.mode);
        if docked {
            t.strip = ui.p.chrome;
            t.bg = ui.p.surface;
            t.fg = ui.p.text_primary;
            t.tab_fg = ui.p.text_secondary;
            t.strip_border = ui.p.border;
        }
        let sessions = panel.sessions.read(cx);
        let active = sessions.active_index();
        let kinds: Vec<TabKind> = sessions.kinds(cx).iter().map(tab_kind).collect();
        let left_running = sessions.left_running();
        let t = if panel.state == PanelState::Collapsed {
            let p = ui.p;
            TermPalette {
                strip: p.surface_1,
                strip_border: p.border_strong,
                bg: p.selection,
                fg: p.text_primary,
                tab_fg: p.text_secondary,
                badge_warn_bg: p.states.degraded.bg,
                badge_warn_fg: p.states.degraded.fg,
                badge_bg: p.surface_2,
                badge_fg: p.text_secondary,
                ..t
            }
        } else {
            t
        };
        let mut tabs = div().flex().items_stretch().min_w_0().overflow_hidden();
        for (i, kind) in kinds.iter().enumerate() {
            let sel = active == Some(i);
            let fg = if sel { t.fg } else { t.tab_fg };
            let mut tab = div()
                .id(("term-tab", i))
                .flex()
                .items_center()
                .gap(space::S3)
                .px(space::S5)
                .when(!docked, |tab| tab.hairline_r(t.strip_border))
                .when(docked, |tab| {
                    tab.my(space::S2).mx(space::S1).rounded(radius::CONTROL)
                })
                .when(sel, |d| d.bg(t.bg))
                .text_color(fg)
                .type_step(if sel { text::SMALL_STRONG } else { text::SMALL })
                .whitespace_nowrap()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    if i == 0 {
                        this.refresh_logs_tab(window, cx);
                    }
                    if let Some(p) = this
                        .model
                        .selected_key()
                        .and_then(|k| this.panels.by_key.get(&k))
                    {
                        p.sessions
                            .clone()
                            .update(cx, |s, cx| s.activate(i, window, cx));
                    }
                }))
                .child(icon(
                    if docked && matches!(kind, TabKind::ContainerShell { .. }) {
                        Glyph::Terminal
                    } else {
                        kind.glyph()
                    },
                    size::ICON,
                    fg,
                ))
                .child(if i == 0 && (docked || panel.logs_scope.is_some()) {
                    let copy = panel
                        .logs_service()
                        .or(d.branch.as_deref())
                        .unwrap_or("main");
                    format!("Logs · {copy}")
                } else if docked {
                    match kind {
                        TabKind::ContainerShell { service, .. } => format!("Shell in {service}"),
                        _ => kind.label(),
                    }
                } else {
                    kind.label()
                });
            if let Some((label, warn)) = kind.badge() {
                let (bg, bfg) = if warn {
                    (t.badge_warn_bg, t.badge_warn_fg)
                } else {
                    (t.badge_bg, t.badge_fg)
                };
                tab = tab.child(
                    div()
                        .flex_none()
                        .px(space::S3)
                        .rounded(radius::PILL)
                        .bg(bg)
                        .text_color(bfg)
                        .type_step(text::MICRO)
                        .child(label),
                );
            }
            if kind.closable() && (!docked || sel) {
                tab = tab.child(
                    div()
                        .id(("term-tab-close", i))
                        .rounded(px(3.))
                        .hover(move |d| d.bg(t.strip_border))
                        .child(icon(Glyph::Close, px(12.), t.tab_fg))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.close_tab(i, window, cx);
                        })),
                );
            }
            tabs = tabs.child(tab);
        }
        let new_tab = div()
            .id("term-new")
            .relative()
            .flex_none()
            .flex()
            .items_center()
            .gap(space::S1)
            .px(space::S5)
            .cursor_pointer()
            .child(icon(Glyph::Plus, size::ICON, t.tab_fg))
            .child(icon(Glyph::ChevronDown, px(12.), t.tab_fg))
            .on_click(cx.listener(|this, _, _, cx| this.open_menu(Menu::Main, cx)))
            .when(
                panel.menu != Menu::Closed && (!docked || panel.menu_anchor == MenuAnchor::Plus),
                |d0| {
                    // Toward the larger space: above when docked, below when
                    // maximized (the strip is then near the top).
                    let anchor = div().absolute().left(px(0.));
                    let anchor = if docked || panel.state == PanelState::Maximized {
                        anchor.top(tok::STRIP + px(4.))
                    } else {
                        anchor.bottom(tok::STRIP + px(4.))
                    };
                    d0.child(
                        gpui_kit::deferred(anchor.child(self.menu(d, panel.menu, ui, cx)))
                            .with_priority(1),
                    )
                },
            )
            .test_support();
        let (size_glyph, find) = match panel.state {
            PanelState::Collapsed => (Glyph::ChevronUp, false),
            PanelState::Open { .. } => (Glyph::Maximize, true),
            PanelState::Maximized => (Glyph::Restore, true),
        };
        let notice = self.panels.error.clone().or_else(|| {
            (left_running > 0).then(|| {
                if left_running == 1 {
                    "1 process from a closed tab is still running".to_owned()
                } else {
                    format!("{left_running} processes from closed tabs are still running")
                }
            })
        });
        div()
            .h(tok::STRIP)
            .flex_none()
            .flex()
            .items_stretch()
            .bg(t.strip)
            .hairline_b(t.strip_border)
            .child(tabs)
            .child(new_tab)
            .child(div().flex_1())
            .children(notice.map(|n| {
                div()
                    .flex()
                    .items_center()
                    .px(space::S5)
                    .type_step(text::SMALL)
                    .text_color(t.badge_warn_fg)
                    .truncate()
                    .child(n)
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S5)
                    .px(space::S5)
                    .when(find && !docked, |d| {
                        d.child(
                            div()
                                .id("term-find")
                                .cursor_pointer()
                                .child(icon(Glyph::Search, size::ICON, t.tab_fg))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(p) = this
                                        .model
                                        .selected_key()
                                        .and_then(|k| this.panels.by_key.get(&k))
                                    {
                                        // Find takes its typing from the
                                        // terminal's keys: focus it too.
                                        p.sessions
                                            .clone()
                                            .update(cx, |s, cx| s.find_focused(window, cx));
                                    }
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("term-size")
                            .cursor_pointer()
                            .child(glyph_icon(size_glyph, size::ICON, t.tab_fg))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let collapsed = this
                                    .model
                                    .selected_key()
                                    .and_then(|k| this.panels.by_key.get(&k))
                                    .is_some_and(|p| p.state == PanelState::Collapsed);
                                if collapsed {
                                    this.toggle_panel(cx);
                                } else {
                                    this.toggle_maximize(cx);
                                }
                            })),
                    )
                    .when(docked, |controls| {
                        controls
                            .child(
                                div()
                                    .id("term-dock-menu")
                                    .relative()
                                    .cursor_pointer()
                                    .child(icon(Glyph::More, size::ICON, t.tab_fg))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_menu_at(Menu::Main, MenuAnchor::More, cx)
                                    }))
                                    .when(
                                        panel.menu != Menu::Closed
                                            && panel.menu_anchor == MenuAnchor::More,
                                        |trigger| {
                                            trigger.child(
                                                gpui_kit::deferred(
                                                    div()
                                                        .absolute()
                                                        .top(px(24.))
                                                        .right_0()
                                                        .child(self.menu(d, panel.menu, ui, cx)),
                                                )
                                                .with_priority(1),
                                            )
                                        },
                                    )
                                    .test_support(),
                            )
                            .child(
                                div()
                                    .id("term-dock-close")
                                    .cursor_pointer()
                                    .child(icon(Glyph::Close, size::ICON, t.tab_fg))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if let Some(key) = this.model.selected_key() {
                                            this.set_state(&key, PanelState::Collapsed, cx);
                                            this.service_focus.focus(window, cx);
                                        }
                                    }))
                                    .test_support(),
                            )
                    }),
            )
    }

    fn handle(&self, ui: &Ui, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui.p;
        div()
            .id("term-handle")
            .h(tok::HANDLE)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .bg(p.surface_1)
            .hairline_t(p.border_strong)
            .cursor_row_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.panels.dragging = true;
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(|this, ev: &ClickEvent, _, cx| {
                if ev.click_count() >= 2 {
                    this.panels.dragging = false;
                    this.toggle_maximize(cx);
                }
            }))
            .child(
                div()
                    .w(tok::GRIP_W)
                    .h(tok::GRIP_H)
                    .rounded(px(2.))
                    .bg(p.border_strong),
            )
    }

    /// The panel for the selected instance: handle, strip and terminal, at
    /// the height its state gives.
    #[cfg(feature = "screenshots")]
    pub(crate) fn show_service_terminal_fixture(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.service_pane.tab = ServiceTab::Terminal;
        self.logs.close();
        self.ensure_panel(window, cx);
        let Some(detail) = self.model.detail() else {
            return;
        };
        let sessions = self.panels.by_key[&detail.key].sessions.clone();
        let look = service_fixture_look(self.ui(cx).p.mode == hack_desktop_ui::tokens::Mode::Dark);
        self.panels.error = None;
        for (service, transcript) in [
            (
                "api",
                concat!(
                    "\x1b[32m/app\x1b[0m # ls src\r\n",
                    "cart.ts  health.ts  search.ts  server.ts\r\n",
                    "\x1b[32m/app\x1b[0m # curl -s localhost:3000/health\r\n",
                    "{\"ok\":true,\"version\":\"example-1.4.0\"}\r\n",
                    "\x1b[32m/app\x1b[0m # \u{2588}",
                ),
            ),
            ("db", "/var/lib/postgresql # "),
        ] {
            let mut options = PtyOptions::new(Path::new("/bin/sh"));
            options.args = [
                "-c".into(),
                "printf '%s' \"$1\"; IFS= read -r line".into(),
                "service-pane-fixture".into(),
                transcript.into(),
            ]
            .into();
            let core = TerminalCore::session(SessionPlan {
                attempts: vec![Launch {
                    options,
                    kind: SessionKind::ContainerShell {
                        service: service.into(),
                        shell: "bash".into(),
                    },
                }],
            })
            .expect("start Ghostty fixture PTY");
            let view = cx.new(|cx| {
                let mut terminal = TerminalView::from_core(core, cx);
                terminal.set_look(look.clone(), cx);
                terminal
            });
            sessions.update(cx, |panel, cx| panel.add_tab(view, window, cx));
        }
        sessions.update(cx, |panel, cx| panel.activate(1, window, cx));
    }

    pub(crate) fn render_service_terminal(
        &self,
        detail: &DetailView,
        ui: &Ui,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(panel) = self.panels.by_key.get(&detail.key) else {
            return div().into_any_element();
        };
        let p = ui.p;
        let collapsed = panel.state == PanelState::Collapsed;
        let command = panel.sessions.read(cx).active().and_then(|view| {
            let SessionKind::ContainerShell { service, shell } = view.read(cx).kind() else {
                return None;
            };
            let branch = detail
                .branch
                .as_ref()
                .map_or_else(String::new, |b| format!(" --branch {b}"));
            Some(format!("hack exec{branch} {service} -- {shell}"))
        });
        div().flex().flex_col().flex_1().min_h_0().gap(space::S6)
            .child(div().flex().flex_col().min_h_0()
                .rounded(radius::PANEL).border_1().border_color(p.border).overflow_hidden()
                .when(!collapsed, |d| d.flex_1())
                .child(self.strip(detail, panel, true, ui, cx))
                .when(!collapsed, |d| {
                    d.children(command.map(|command| {
                        div().px(space::S6).pt(space::S4).pb(space::S2)
                            .type_step(text::MONO).text_color(p.text_muted)
                            .font_family(ui.mono.clone()).truncate().child(command)
                    })).child(div().flex_1().min_h_0().child(panel.sessions.clone()))
                }))
            .when(panel.state != PanelState::Maximized, |d| d.child(
                div().type_step(text::SMALL).text_color(p.text_muted)
                    .child(if cfg!(target_os = "macos") {
                        "⌘J shows or hides the drawer. Your terminal tabs stay open when you switch tabs."
                    } else {
                        "Ctrl+Shift+J shows or hides the drawer. Your terminal tabs stay open when you switch tabs."
                    }),
            )).into_any_element()
    }

    pub(crate) fn terminal_area(
        &mut self,
        d: &DetailView,
        ui: &Ui,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_panel(window, cx);
        self.reconcile_panel(d, window, cx);
        let Some(panel) = self.panels.by_key.get(&d.key) else {
            return div().into_any_element();
        };
        let state = panel.state;
        if matches!(self.tab, 1 | crate::config_view::TAB) && state == PanelState::Collapsed {
            return div().into_any_element();
        }
        let sessions = panel.sessions.clone();
        let strip = self.strip(d, panel, false, ui, cx).into_any_element();
        let bar = self.logs_bar(d, panel, ui, cx);
        let surface = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(TermPalette::for_mode(ui.p.mode).bg)
            .children(bar)
            .child(div().flex_1().min_h_0().child(sessions))
            .into_any_element();
        let base = div().flex().flex_col().min_h_0().relative();
        match state {
            PanelState::Collapsed => base
                .flex_none()
                .child(self.handle(ui, cx))
                .child(strip)
                .into_any_element(),
            PanelState::Open { fraction_milli } => base
                .flex_none()
                .h(relative(f32::from(fraction_milli) / 1000.))
                .child(self.handle(ui, cx))
                .child(strip)
                .child(surface)
                .into_any_element(),
            PanelState::Maximized => base.flex_1().child(strip).child(surface).into_any_element(),
        }
    }
}

/// The xterm-256 entry `hack logs --pretty` gives a service's name.
fn service_palette_index(service: &str) -> u8 {
    const PALETTE: [u8; 20] = [
        33, 39, 45, 69, 75, 81, 87, 93, 99, 105, 111, 141, 147, 153, 159, 165, 171, 177, 183, 189,
    ];
    // The CLI hashes UTF-16 code units, without a `#<n>` replica suffix.
    let base = service
        .rsplit_once('#')
        .filter(|(base, n)| {
            !base.is_empty() && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
        })
        .map_or(service, |(base, _)| base);
    let mut hash: u32 = 0x811c_9dc5;
    for unit in base.encode_utf16() {
        hash ^= u32::from(unit);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    PALETTE[(hash % PALETTE.len() as u32) as usize]
}

/// The colour `hack logs --pretty` gives a service's name: FNV-1a over the
/// name, into the same xterm-256 palette entries (src/ui/log-format.ts), so
/// a pill's dot matches the prefix in the stream.
pub(crate) fn service_hue(service: &str) -> gpui_kit::Hsla {
    // The CLI hashes UTF-16 code units and drops a `#<n>` replica suffix.
    let index = service_palette_index(service);
    // xterm-256 colour cube: 16 + 36r + 6g + b.
    let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * u32::from(v) };
    let cube = index - 16;
    let rgb = (level(cube / 36) << 16) | (level((cube / 6) % 6) << 8) | level(cube % 6);
    gpui_kit::rgb(rgb).into()
}

/// What `--drive` (see `drive.rs`) calls: each is what the matching click
/// or key calls, plus a read of the result.
impl HackApp {
    fn selected_panel(&self) -> Option<&ProjectPanel> {
        self.panels.by_key.get(&self.model.detail()?.key)
    }

    fn active_view(&self, cx: &App) -> Option<Entity<TerminalView>> {
        self.selected_panel()?.sessions.read(cx).active().cloned()
    }

    /// Select an instance and create its panel. False until live data has
    /// it.
    pub(crate) fn drive_select(
        &mut self,
        key: &InstanceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.select_instance(key.clone(), cx);
        if self.model.detail().is_none_or(|d| {
            d.key.project != key.project
                || d.key.branch != key.branch
                || (key.checkout.is_some() && d.key.checkout != key.checkout)
        }) {
            return false;
        }
        self.ensure_panel(window, cx);
        self.selected_panel().is_some()
    }

    pub(crate) fn drive_activate(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let panel = self.selected_panel().ok_or("no instance selected")?;
        let sessions = panel.sessions.clone();
        if index >= sessions.read(cx).tab_count() {
            return Err(format!("there is no tab {index}"));
        }
        sessions.update(cx, |s, cx| s.activate(index, window, cx));
        Ok(())
    }

    /// The new-tab menu entry that `want` matches.
    pub(crate) fn drive_menu_choice(&self, want: &NewTab) -> Result<NewTab, String> {
        let d = self.model.detail().ok_or("no instance selected")?;
        let offered: Vec<NewTab> = self
            .menu_entries(&d)
            .into_iter()
            .filter_map(|(_, _, tab)| tab)
            .collect();
        offered
            .iter()
            .find(|t| *t == want)
            .cloned()
            .ok_or_else(|| format!("not in the new-tab menu, which offers {offered:?}"))
    }

    /// Open a tab the menus offer, as their click does. Returns the tab
    /// count before, so the caller can wait for the new one.
    pub(crate) fn drive_open(
        &mut self,
        tab: NewTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<usize, String> {
        let d = self.model.detail().ok_or("no instance selected")?;
        let before = self
            .drive_tab_count(cx)
            .ok_or("the instance has no panel; select it first")?;
        self.user_navigated();
        self.open_tab(&d, tab, window, cx);
        Ok(before)
    }

    /// The "Host shell with env…" choice for `overlay` (and `scope`).
    pub(crate) fn drive_env_choice(
        &self,
        overlay: &str,
        scope: Option<&str>,
    ) -> Result<NewTab, String> {
        let entries = self.env_entries()?;
        entries
            .iter()
            .map(|(_, tab)| tab)
            .find(|tab| {
                matches!(tab, NewTab::HostWithEnv { overlay: o, scope: s, .. }
                    if o == overlay && scope.is_none_or(|want| want == s))
            })
            .cloned()
            .ok_or_else(|| {
                let offered: Vec<&String> = entries.iter().map(|(l, _)| l).collect();
                format!("no env choice {overlay} (offered: {offered:?})")
            })
    }

    pub(crate) fn drive_tab_count(&self, cx: &App) -> Option<usize> {
        Some(self.selected_panel()?.sessions.read(cx).tab_count())
    }

    /// The active tab's label and env badge, as the strip shows them.
    pub(crate) fn drive_active_label(&self, cx: &App) -> Option<String> {
        let view = self.active_view(cx)?;
        let kind = view.read(cx).kind().clone();
        Some(match kind.badge() {
            Some(b) => format!("{} [{} {:?}]", kind.label(), b.text, b.tone),
            None => kind.label(),
        })
    }

    /// Paste into the active tab as the Paste action does: into find while
    /// it is open, otherwise to the program (nothing reaches a read-only
    /// tab's). Reports a notice the tab shows (a refused paste).
    pub(crate) fn drive_paste(
        &mut self,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let view = self.active_view(cx).ok_or("no active tab")?;
        view.update(cx, |v, cx| v.paste(text, cx));
        Ok(view
            .read(cx)
            .notice()
            .map(|n| format!(" (notice: {n})"))
            .unwrap_or_default())
    }

    /// The notice the active tab shows (a refused paste), if any.
    pub(crate) fn drive_notice(&self, cx: &App) -> Option<String> {
        let view = self.active_view(cx)?;
        view.read(cx).notice().map(str::to_owned)
    }

    /// How many cells on the active tab's screen carry a colour or style
    /// (a foreground other than the default, a background, bold, faint,
    /// italic or underline). For `--drive`: styled output reached the grid.
    pub(crate) fn drive_styled_cells(&self, cx: &mut Context<Self>) -> usize {
        let Some(view) = self.active_view(cx) else {
            return 0;
        };
        view.update(cx, |v, _| {
            v.emulator()
                .frame()
                .map(|f| {
                    f.rows
                        .iter()
                        .flatten()
                        .filter(|c| !c.text.trim().is_empty())
                        .filter(|c| {
                            c.fg != f.foreground
                                || c.bg.is_some()
                                || c.bold
                                || c.faint
                                || c.italic
                                || c.underline
                        })
                        .count()
                })
                .unwrap_or_default()
        })
    }

    /// The active tab's screen, row by row.
    pub(crate) fn drive_screen(&self, cx: &mut Context<Self>) -> String {
        let Some(view) = self.active_view(cx) else {
            return String::new();
        };
        view.update(cx, |v, _| {
            v.emulator()
                .frame()
                .map(|f| {
                    (0..f.rows.len())
                        .map(|r| f.row_text(r))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default()
        })
    }

    /// Every session leader any tab has started (closed and replaced
    /// tabs and fallbacks included) and the tab's label, in every panel.
    pub(crate) fn drive_sessions(&self, cx: &App) -> Vec<(u32, String)> {
        self.panels
            .by_key
            .values()
            .flat_map(|panel| panel.sessions.read(cx).leaders(cx))
            .collect()
    }

    /// Where `check-container` runs the CLI for the selected instance.
    pub(crate) fn drive_target(&self) -> Result<crate::drive::Target, String> {
        let hack = self
            .source
            .hack_program()
            .ok_or("needs the hack CLI (live data)")?;
        let (root, native, branch) = self.instance_root().ok_or("no instance selected")?;
        Ok(crate::drive::Target {
            hack,
            root,
            native,
            branch,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(plan: &SessionPlan) -> Vec<Vec<String>> {
        plan.attempts
            .iter()
            .map(|a| {
                a.options
                    .args
                    .iter()
                    .map(|s| s.to_string_lossy().into_owned())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn opening_service_logs_in_terminal_preserves_the_branch_and_service() {
        let plan = logs_plan_for_service(
            Path::new("/bin/hack"),
            Path::new("/work/wt"),
            Some("feature-search"),
            true,
            Some("api"),
        )
        .expect("valid names");
        assert_eq!(
            argv(&plan),
            [[
                "logs",
                "--branch",
                "feature-search",
                "--tail",
                "500",
                "--pretty",
                "api"
            ]]
        );
        assert!(
            logs_plan_for_service(
                Path::new("/bin/hack"),
                Path::new("/work/wt"),
                None,
                true,
                Some("--help")
            )
            .is_err()
        );
    }

    #[test]
    fn the_logs_tab_runs_hack_logs_read_only_in_the_instance_checkout() {
        let plan = logs_plan(Path::new("/bin/hack"), Path::new("/work/p"), None, true).unwrap();
        assert_eq!(argv(&plan), [["logs", "--tail", "500", "--pretty"]]);
        assert_eq!(plan.kind(), &SessionKind::Logs, "read-only");
        assert_eq!(
            plan.attempts[0].options.cwd.as_deref(),
            Some(Path::new("/work/p"))
        );
        let names: Vec<String> = plan.attempts[0]
            .options
            .env
            .iter()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            ["TERM", "COLORTERM", "TERM_PROGRAM"],
            "names only, no values from the app"
        );
        let stopped = logs_plan(
            Path::new("/bin/hack"),
            Path::new("/work/wt"),
            Some("fix-login"),
            false,
        )
        .unwrap();
        assert_eq!(
            argv(&stopped),
            [[
                "logs",
                "--branch",
                "fix-login",
                "--no-follow",
                "--tail",
                "500",
                "--pretty"
            ]]
        );
    }

    fn env_of(plan: &SessionPlan) -> Vec<Vec<(String, String)>> {
        plan.attempts
            .iter()
            .map(|a| {
                a.options
                    .env
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.to_string_lossy().into_owned(),
                            v.to_string_lossy().into_owned(),
                        )
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn every_cli_tab_selects_the_instance_backend_and_an_absolute_path_and_nothing_else() {
        let hack = Path::new("/bin/hack");
        let root = Path::new("/work/p");
        for native in [false, true] {
            let backend = if native { "native" } else { "compose" };
            for plan in [
                container_plan(hack, root, None, "api").unwrap(),
                logs_plan(hack, root, None, true).unwrap(),
                host_env_plan(hack, root, "staging", "api", false).unwrap(),
            ] {
                let path = std::ffi::OsStr::new(".:/usr/bin::rel/bin:/opt/x/bin");
                for env in env_of(&for_cli(plan, native, Some(path))) {
                    let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
                    assert_eq!(
                        names,
                        [
                            "TERM",
                            "COLORTERM",
                            "TERM_PROGRAM",
                            "HACK_RUNTIME_BACKEND",
                            "PATH"
                        ]
                    );
                    assert_eq!(env[3].1, backend, "every attempt, bash and sh alike");
                    assert_eq!(
                        env[4].1, "/usr/bin:/opt/x/bin",
                        "empty and relative entries never reach the CLI"
                    );
                }
            }
        }
    }

    // A headless app needs GPUI's test support (the `screenshots` feature).
    #[cfg(feature = "screenshots")]
    #[test]
    fn the_search_key_reaches_a_focused_terminal_off_macos() {
        use gpui_kit::{KeyContext, Keystroke};
        let mut cx = gpui_kit::HeadlessAppContext::with_platform(
            std::sync::Arc::new(gpui_kit::NoopTextSystem::new()),
            std::sync::Arc::new(hack_desktop_ui::icons::Assets),
            || Ok(None),
        );
        cx.update(crate::view::bind_keys);
        let keymap = cx.update(|cx| cx.key_bindings());
        let key = Keystroke::parse(crate::view::SEARCH_KEY).expect("search key");
        let window = KeyContext::parse("HackWindow").expect("context");
        let terminal = KeyContext::parse("Terminal").expect("context");
        let searches = |stack: &[KeyContext]| {
            keymap
                .borrow()
                .bindings_for_input(std::slice::from_ref(&key), stack)
                .0
                .iter()
                .any(|b| b.action().partial_eq(&crate::view::FocusSearch))
        };
        assert!(
            searches(std::slice::from_ref(&window)),
            "search outside a terminal"
        );
        assert_eq!(
            searches(&[window, terminal]),
            cfg!(target_os = "macos"),
            "off macOS, Ctrl-K in a terminal goes to the shell"
        );
    }

    /// The new-tab menu during a slow and a failed refresh: the last good
    /// service shells, never an empty list.
    #[cfg(feature = "screenshots")]
    #[test]
    fn the_new_tab_menu_keeps_its_shells_while_a_refresh_is_slow_or_fails() {
        use hack_desktop_core::fixtures::Fixture;
        use hack_desktop_core::source::{FixtureSource, SourceError};
        use hack_desktop_core::viewmodel::Event;
        let mut cx = gpui_kit::HeadlessAppContext::with_platform(
            std::sync::Arc::new(gpui_kit::NoopTextSystem::new()),
            std::sync::Arc::new(hack_desktop_ui::icons::Assets),
            || Ok(None),
        );
        cx.update(gpui_kit::init);
        let options = gpui_kit::WindowOptions {
            focus: false,
            show: false,
            ..gpui_kit::WindowOptions::default()
        };
        let (_, app) = cx
            .update(|cx| {
                gpui_kit::open_window(options, cx, |window, cx| {
                    cx.new(|cx| {
                        let mut a = crate::view::HackApp::new(
                            std::sync::Arc::new(FixtureSource(Fixture::Running)),
                            false,
                            window,
                            cx,
                        );
                        a.select("storefront");
                        a
                    })
                })
            })
            .expect("open a headless window");
        let labels = |cx: &mut gpui_kit::HeadlessAppContext| {
            cx.update(|cx| {
                let a = app.read(cx);
                let d = a.model.detail().expect("storefront is selected");
                a.menu_entries(&d)
                    .into_iter()
                    .map(|(label, _, _)| label)
                    .filter(|l| l.starts_with("Shell in"))
                    .collect::<Vec<_>>()
            })
        };
        let good = labels(&mut cx);
        assert_eq!(
            good,
            [
                "Shell in api",
                "Shell in db",
                "Shell in web",
                "Shell in worker"
            ]
        );
        // A refresh in flight: nothing has answered yet.
        cx.update(|cx| {
            app.update(cx, |a, _| {
                let _token = a.model.begin_refresh();
                a.model.apply(Event::Refreshed(Err(SourceError::Pending)));
            });
        });
        assert_eq!(labels(&mut cx), good, "a slow refresh changes nothing");
        // The refresh failed: the last good list, marked.
        cx.update(|cx| {
            app.update(cx, |a, _| {
                a.model.apply(Event::Refreshed(Err(SourceError::Cli {
                    code: "E_TIMEOUT".into(),
                    message: "the read timed out".into(),
                    failed: vec![],
                })));
            });
        });
        assert_eq!(
            labels(&mut cx),
            [
                "Shell in api (last known)",
                "Shell in db (last known)",
                "Shell in web (last known)",
                "Shell in worker (last known)"
            ]
        );
    }

    /// The Logs tab a new panel starts with is not the user navigating: the
    /// launch setup check may still open setup. Opening the new-tab menu is.
    #[cfg(feature = "screenshots")]
    #[test]
    fn an_automatic_logs_tab_does_not_cancel_the_launch_setup_check() {
        use hack_desktop_core::fixtures::Fixture;
        use hack_desktop_core::source::FixtureSource;
        let mut cx = gpui_kit::HeadlessAppContext::with_platform(
            std::sync::Arc::new(gpui_kit::NoopTextSystem::new()),
            std::sync::Arc::new(hack_desktop_ui::icons::Assets),
            || Ok(None),
        );
        cx.update(gpui_kit::init);
        let options = gpui_kit::WindowOptions {
            focus: false,
            show: false,
            ..gpui_kit::WindowOptions::default()
        };
        let (window, app) = cx
            .update(|cx| {
                gpui_kit::open_window(options, cx, |window, cx| {
                    cx.new(|cx| {
                        let mut a = crate::view::HackApp::new(
                            std::sync::Arc::new(FixtureSource(Fixture::Running)),
                            false,
                            window,
                            cx,
                        );
                        a.select("storefront");
                        a.setup_on_launch = true;
                        a
                    })
                })
            })
            .expect("open a headless window");
        cx.update_window(window, |_, window, cx| {
            app.update(cx, |a, cx| a.ensure_panel(window, cx));
        })
        .expect("window");
        assert!(
            cx.update(|cx| app.read(cx).setup_on_launch),
            "the panel's own Logs tab is not navigation"
        );
        cx.update(|cx| app.update(cx, |a, cx| a.open_menu(Menu::Main, cx)));
        assert!(!cx.update(|cx| app.read(cx).setup_on_launch));
    }

    #[test]
    fn a_cli_tab_runs_only_in_a_checkout_the_cli_selects_exactly() {
        let base = std::env::temp_dir().join(format!("hack-cli-root-{}", std::process::id()));
        let project = base.join("p");
        std::fs::create_dir_all(project.join(".hack")).unwrap();
        std::fs::write(project.join(".hack/docker-compose.yml"), "services: {}\n").unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        for d in [&base, &project, &project.join(".hack")] {
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::set_permissions(
            project.join(".hack/docker-compose.yml"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        assert_eq!(
            cli_root(&project).expect("the project's own checkout"),
            std::fs::canonicalize(&project).unwrap()
        );
        // A plain folder inside the project: the CLI would walk up to `p`.
        let inner = project.join("src");
        std::fs::create_dir_all(&inner).unwrap();
        let refused = cli_root(&inner).expect_err("a folder without its own marker");
        assert!(refused.starts_with("Not running this action"), "{refused}");
        assert!(cli_root(Path::new("relative/p")).is_err());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_container_shell_targets_the_branch_instance() {
        let plan = container_plan(
            Path::new("/bin/hack"),
            Path::new("/work/wt"),
            Some("fix-login"),
            "api",
        )
        .unwrap();
        assert_eq!(
            argv(&plan),
            [
                ["exec", "--branch", "fix-login", "api", "--", "bash"],
                ["exec", "--branch", "fix-login", "api", "--", "sh"],
            ]
        );
        let base =
            container_plan(Path::new("/bin/hack"), Path::new("/work/p"), None, "api").unwrap();
        assert_eq!(argv(&base)[0], ["exec", "api", "--", "bash"]);
    }

    #[test]
    fn env_choices_offer_the_base_environment_when_no_overlay_is_named() {
        use hack_desktop_core::env::EnvSelection;
        let scopes = vec!["global".to_owned(), "api".to_owned()];
        // Only hack.env.default.yaml: default and effective are null.
        let base = env_choices(&EnvSelection::default(), &scopes, None).unwrap();
        let labels: Vec<&str> = base.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, ["env base · global", "env base · api"]);
        assert!(base.iter().all(|(_, t)| matches!(
            t,
            NewTab::HostWithEnv {
                is_default: true,
                ..
            }
        )));
        // Named overlays: default (neutral) and effective (warns).
        let named = EnvSelection {
            requested: Some("staging".into()),
            default: Some("local".into()),
            effective: Some("staging".into()),
        };
        let choices = env_choices(&named, &scopes[1..], None).unwrap();
        assert_eq!(
            choices.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>(),
            ["env local · api", "env staging · api"]
        );
        assert!(matches!(
            choices[1].1,
            NewTab::HostWithEnv {
                is_default: false,
                ..
            }
        ));
        // No scope at all: nothing to offer, said plainly.
        assert!(env_choices(&named, &[], None).is_err());
        assert_eq!(env_choices(&named, &[], Some("api")).unwrap().len(), 2);
    }

    #[test]
    fn names_that_could_be_options_never_reach_argv() {
        for bad in ["--rm", "-x", "a b", ""] {
            assert!(
                container_plan(Path::new("/bin/hack"), Path::new("/w"), None, bad).is_err(),
                "{bad:?}"
            );
            assert!(
                logs_plan(Path::new("/bin/hack"), Path::new("/w"), Some(bad), true).is_err(),
                "{bad:?}"
            );
            assert!(
                host_env_plan(Path::new("/bin/hack"), Path::new("/w"), bad, "api", true).is_err(),
                "{bad:?}"
            );
        }
        let ok = host_env_plan(
            Path::new("/bin/hack"),
            Path::new("/w"),
            "staging",
            "api",
            false,
        )
        .unwrap();
        assert_eq!(
            argv(&ok),
            [["host", "shell", "--env", "staging", "--scope", "api"]]
        );
        assert_eq!(
            tab_kind(ok.kind()).badge(),
            Some(("env staging · api".into(), true)),
            "warns when not the default overlay"
        );
    }
}

/// The panel in a headless window, on fixtures.
#[cfg(all(test, feature = "screenshots"))]
mod window_tests {
    use std::sync::Arc;

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, HeadlessAppContext, WindowOptions};
    use hack_desktop_core::fixtures::{self, Fixture};
    use hack_desktop_core::source::FixtureSource;

    use super::*;

    fn open(live: bool) -> (HeadlessAppContext, AnyWindowHandle, Entity<HackApp>) {
        // GPUI's test platform with its no-op text system: libtest runs this
        // off the main thread, where macOS cannot build the real platform.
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
                gpui_kit::open_window(options, cx, move |window, cx| {
                    cx.new(|cx| {
                        let mut app = HackApp::new(
                            Arc::new(FixtureSource(Fixture::Running)),
                            live,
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

    fn draw(cx: &mut HeadlessAppContext, window: AnyWindowHandle, app: &Entity<HackApp>) {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            app.update(cx, |a, cx| a.settle_terminals(cx));
            window.render_frame(cx);
        })
        .expect("draw");
    }

    fn panel(cx: &mut HeadlessAppContext, app: &Entity<HackApp>) -> Entity<TerminalPanel> {
        cx.update(|cx| {
            let a = app.read(cx);
            let key = a.model.selected_key().expect("selected");
            a.panels.by_key[&key].sessions.clone()
        })
    }

    fn logs_text(cx: &mut HeadlessAppContext, app: &Entity<HackApp>) -> String {
        let sessions = panel(cx, app);
        cx.update(|cx| {
            let view = sessions.read(cx).tab(0).cloned().expect("a Logs tab");
            view.update(cx, |v, _| {
                let f = v.emulator().frame().expect("frame");
                (0..f.rows.len())
                    .map(|r| f.row_text(r))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        })
    }

    #[test]
    fn a_live_window_never_shows_fixture_lines_as_logs() {
        let (mut cx, window, app) = open(true);
        draw(&mut cx, window, &app);
        let text = logs_text(&mut cx, &app);
        assert!(text.contains("hack CLI was not found"), "{text:?}");
        assert!(
            !text.contains("checkpoint complete"),
            "fixture lines: {text:?}"
        );
        // Fixtures show fixture lines.
        let (mut cx, window, app) = open(false);
        draw(&mut cx, window, &app);
        assert!(logs_text(&mut cx, &app).contains("checkpoint complete"));
    }

    #[test]
    fn leaving_a_service_restores_the_instance_logs_without_replacing_the_drawer() {
        let (mut cx, window, app) = open(false);
        draw(&mut cx, window, &app);
        let drawer = panel(&mut cx, &app);
        cx.update_window(window, |_, window, cx| {
            let key = app.read(cx).model.selected_key().unwrap();
            app.update(cx, |app, cx| {
                app.select_service(key.clone(), "api".into(), window, cx);
                app.open_service_logs_in_terminal(window, cx);
            });
            assert!(app.read(cx).panels.by_key[&key].logs_scope.is_some());
            let scoped = drawer.read(cx).tab(0).cloned().unwrap();
            app.update(cx, |app, cx| app.select_instance(key.clone(), cx));
            window.render_frame(cx);
            let restored = &app.read(cx).panels.by_key[&key];
            assert!(restored.logs_scope.is_none());
            assert_eq!(restored.sessions, drawer);
            assert_ne!(drawer.read(cx).tab(0), Some(&scoped));
        })
        .unwrap();
    }

    #[test]
    fn reopening_a_service_shell_reuses_the_live_tab_and_leaves_ended_scrollback() {
        let fixture = ServiceShellFixture::new();
        let (mut cx, window, app) = open(false);
        cx.update_window(window, |_, window, cx| {
            app.update(cx, |app, cx| {
                fixture.install(app, Fixture::Running, cx);
                app.open_service_shell("api", window, cx);
            });
            let key = app.read(cx).model.selected_key().unwrap();
            let sessions = app.read(cx).panels.by_key[&key].sessions.clone();
            let first = sessions.read(cx).tab(1).cloned().unwrap();
            ServiceShellFixture::exit(&first, cx);

            app.update(cx, |app, cx| app.open_service_shell("api", window, cx));
            let reopened = sessions.read(cx).active().cloned().unwrap();
            assert_ne!(reopened, first);
            ServiceShellFixture::wait_for(&reopened, "/app #", false, cx);
            assert_eq!(sessions.read(cx).tab(1), Some(&first));

            app.update(cx, |app, cx| app.open_service_shell("api", window, cx));
            assert_eq!(sessions.read(cx).active(), Some(&reopened));
            assert_eq!(sessions.read(cx).tab_count(), 3);
            app.update(cx, |app, cx| app.close_all_terminals(window, cx));
        })
        .unwrap();
    }

    #[test]
    fn resource_logs_reopen_a_collapsed_panel_and_select_logs() {
        let (mut cx, window, app) = open(false);
        draw(&mut cx, window, &app);
        let sessions = panel(&mut cx, &app);
        cx.update_window(window, |_, window, cx| {
            let shell = cx.new(|cx| TerminalView::from_core(note_core("shell\r\n").unwrap(), cx));
            sessions.update(cx, |s, cx| s.add_tab(shell, window, cx));
            app.update(cx, |a, cx| {
                a.toggle_panel(cx);
                let key = a.model.selected_key().unwrap();
                assert_eq!(a.panels.by_key[&key].state, PanelState::Collapsed);
                a.show_resources(cx);
                a.open_resource_logs(key.clone(), window, cx);
                assert_ne!(a.panels.by_key[&key].state, PanelState::Collapsed);
                assert_eq!(sessions.read(cx).active_index(), Some(0));
            });
        })
        .unwrap();
    }

    #[test]
    fn a_background_logs_restart_keeps_the_tab_focus_and_collapsed_panel() {
        let (mut cx, window, app) = open(false);
        draw(&mut cx, window, &app);
        let sessions = panel(&mut cx, &app);
        // The user works in a second tab (from a file: no shell starts) and
        // collapses the panel.
        cx.update_window(window, |_, window, cx| {
            let view = cx.new(|cx| TerminalView::from_core(note_core("shell\r\n").unwrap(), cx));
            sessions.update(cx, |s, cx| s.add_tab(view, window, cx));
        })
        .unwrap();
        let logs = cx.update(|cx| sessions.read(cx).tab(0).cloned().unwrap());
        cx.update(|cx| {
            app.update(cx, |a, cx| {
                a.toggle_panel(cx);
                let key = a.model.selected_key().unwrap();
                a.panels.by_key.get_mut(&key).unwrap().logs_follow = false;
            });
        });
        draw(&mut cx, window, &app);
        let (new_logs, active) = cx.update(|cx| {
            let s = sessions.read(cx);
            (s.tab(0).cloned().unwrap(), s.active_index())
        });
        assert_ne!(new_logs.entity_id(), logs.entity_id(), "Logs restarted");
        assert_eq!(active, Some(1), "the tab being worked in stays active");
        let state = cx.update(|cx| {
            let a = app.read(cx);
            a.panels.by_key[&a.model.selected_key().unwrap()].state
        });
        assert_eq!(
            state,
            PanelState::Collapsed,
            "a collapsed panel stays collapsed"
        );
    }

    #[test]
    fn a_new_checkout_ends_the_old_sessions_and_starts_again() {
        let (mut cx, window, app) = open(false);
        draw(&mut cx, window, &app);
        let sessions = panel(&mut cx, &app);
        // A second tab, from a file: no shell is started by this test.
        cx.update_window(window, |_, window, cx| {
            let view = cx.new(|cx| TerminalView::from_core(note_core("second\r\n").unwrap(), cx));
            sessions.update(cx, |s, cx| s.add_tab(view, window, cx));
        })
        .unwrap();
        let first_logs = cx.update(|cx| sessions.read(cx).tab(0).cloned().unwrap());
        assert_eq!(cx.update(|cx| sessions.read(cx).tab_count()), 2);
        // The instance's checkout changes under the panel.
        cx.update(|cx| {
            app.update(cx, |a, _| {
                let key = a.model.selected_key().unwrap();
                let panel = a.panels.by_key.get_mut(&key).unwrap();
                panel.checkout = Some(("/elsewhere/checkout".into(), false));
                panel.origin = Some(RuntimeTarget {
                    root: "/elsewhere/checkout".into(),
                    native: false,
                    compose_project: Some("legacy".into()),
                });
            });
        });
        draw(&mut cx, window, &app);
        let (count, logs) = cx.update(|cx| {
            let s = sessions.read(cx);
            (s.tab_count(), s.tab(0).cloned().unwrap())
        });
        assert_eq!(count, 1, "the old tabs are closed, Logs starts again");
        assert_ne!(
            logs.entity_id(),
            first_logs.entity_id(),
            "a new Logs session"
        );
    }

    #[test]
    fn runtime_reconciliation_preserves_host_shells_and_window_focus() {
        for missing_checkout in [false, true] {
            let (mut cx, window, app) = open(false);
            draw(&mut cx, window, &app);
            let sessions = panel(&mut cx, &app);
            let external_focus = cx.update(|cx| app.update(cx, |_, cx| cx.focus_handle()));
            let (host, first_logs) = cx
                .update_window(window, |_, window, cx| {
                    let make_tab = |kind, cx: &mut App| {
                        let core = TerminalCore::session(SessionPlan {
                            attempts: vec![Launch {
                                kind,
                                options: PtyOptions::new("/usr/bin/true"),
                            }],
                        })
                        .unwrap();
                        cx.new(|cx| TerminalView::from_core(core, cx))
                    };
                    let host = make_tab(SessionKind::HostShell { shell: "sh".into() }, cx);
                    let container = make_tab(
                        SessionKind::ContainerShell {
                            shell: "sh".into(),
                            service: "api".into(),
                        },
                        cx,
                    );
                    let first = sessions.read(cx).tab(0).cloned().unwrap();
                    sessions.update(cx, |s, cx| {
                        s.add_tab(host.clone(), window, cx);
                        s.add_tab(container, window, cx);
                    });
                    window.focus(&external_focus, cx);
                    (host, first)
                })
                .unwrap();
            cx.update(|cx| {
                app.update(cx, |app, _| {
                    let key = app.model.selected_key().unwrap();
                    if missing_checkout {
                        let mut snapshot = app.model.snapshot().unwrap().clone();
                        let project = snapshot
                            .projects
                            .projects
                            .iter_mut()
                            .find(|project| project.name == key.project)
                            .unwrap();
                        project.repo_root = None;
                        app.model
                            .apply(hack_desktop_core::viewmodel::Event::Refreshed(Ok(snapshot)));
                    } else {
                        app.panels
                            .by_key
                            .get_mut(&key)
                            .unwrap()
                            .origin
                            .as_mut()
                            .unwrap()
                            .compose_project = Some("previous-stack".into());
                    }
                });
            });
            draw(&mut cx, window, &app);
            cx.update_window(window, |_, window, cx| {
                let panel = sessions.read(cx);
                assert_eq!(panel.tab_count(), 2);
                assert_eq!(panel.active().unwrap().entity_id(), host.entity_id());
                assert_ne!(panel.tab(0).unwrap().entity_id(), first_logs.entity_id());
                assert!(external_focus.contains_focused(window, cx));
            })
            .unwrap();
        }
    }

    #[test]
    fn an_instance_that_starts_gets_its_logs_once() {
        let (mut cx, window, app) = open(false);
        draw(&mut cx, window, &app);
        let sessions = panel(&mut cx, &app);
        // The fixture's Logs tab is a finite read and has ended.
        let ended = cx.update(|cx| sessions.read(cx).tab(0).cloned().unwrap());
        assert!(cx.update(|cx| matches!(ended.read(cx).status(), TermStatus::Ended(_))));
        // Its Logs session is a finite read (started while stopped), and the
        // instance runs now.
        cx.update(|cx| {
            app.update(cx, |a, _| {
                let key = a.model.selected_key().unwrap();
                a.panels.by_key.get_mut(&key).unwrap().logs_follow = false;
            });
        });
        draw(&mut cx, window, &app);
        let restarted = cx.update(|cx| sessions.read(cx).tab(0).cloned().unwrap());
        assert_ne!(restarted.entity_id(), ended.entity_id(), "restarted once");
        // Still running on the next frames: not restarted again, even though
        // the (fixture) stream ends again.
        draw(&mut cx, window, &app);
        draw(&mut cx, window, &app);
        let later = cx.update(|cx| sessions.read(cx).tab(0).cloned().unwrap());
        assert_eq!(
            later.entity_id(),
            restarted.entity_id(),
            "not on every frame"
        );
    }

    #[test]
    fn the_drawer_pills_filter_the_logs_stream_and_all_clears_it() {
        let (mut cx, window, app) = open(false);
        draw(&mut cx, window, &app);
        cx.update_window(window, |_, window, cx| {
            assert!(
                window.try_find(("logs-pill", 0_usize)).is_some(),
                "All pill"
            );
            window.click(("logs-pill", 1_usize), cx);
        })
        .unwrap();
        let filtered = cx.update(|cx| {
            let a = app.read(cx);
            let key = a.model.selected_key().unwrap();
            let first = a.model.detail().unwrap().services[0].name.clone();
            (a.panels.by_key[&key].logs_filter.clone(), first)
        });
        assert_eq!(filtered.0.as_deref(), Some(filtered.1.as_str()));
        draw(&mut cx, window, &app);
        cx.update_window(window, |_, window, cx| {
            window.click(("logs-pill", 0_usize), cx)
        })
        .unwrap();
        let cleared = cx.update(|cx| {
            let a = app.read(cx);
            a.panels.by_key[&a.model.selected_key().unwrap()]
                .logs_filter
                .clone()
        });
        assert_eq!(cleared, None);
    }

    #[test]
    fn pause_stops_following_new_lines_and_resume_follows_again() {
        let (mut cx, window, app) = open(false);
        draw(&mut cx, window, &app);
        let sessions = panel(&mut cx, &app);
        let following = |cx: &mut HeadlessAppContext| {
            cx.update(|cx| sessions.read(cx).tab(0).unwrap().read(cx).follow())
        };
        assert!(following(&mut cx));
        cx.update_window(window, |_, window, cx| window.click("logs-pause", cx))
            .unwrap();
        assert!(!following(&mut cx));
        draw(&mut cx, window, &app);
        cx.update_window(window, |_, window, cx| window.click("logs-pause", cx))
            .unwrap();
        assert!(following(&mut cx));
    }

    #[test]
    fn a_project_with_a_drawer_has_no_logs_tab() {
        let (mut cx, window, app) = open(false);
        draw(&mut cx, window, &app);
        assert!(crate::project_header::tabs().iter().all(|(i, _)| *i != 1));
        cx.update(|cx| {
            app.update(cx, |a, cx| a.set_tab(1, cx));
            assert_eq!(
                app.read(cx).tab,
                0,
                "the Logs tab index falls back to Services"
            );
        });
    }
}

#[cfg(test)]
mod hue_tests {
    #[test]
    fn service_colours_match_the_cli_pretty_output() {
        // `hack logs --pretty` under a TTY, src/ui/log-format.ts colorHashed.
        for (service, index) in [
            ("api", 93),
            ("db", 69),
            ("web", 81),
            ("worker", 93),
            ("caddy#2", 171),
        ] {
            assert_eq!(super::service_palette_index(service), index, "{service}");
        }
    }

    #[test]
    fn a_filtered_stream_follows_only_while_its_service_runs() {
        use hack_desktop_core::fixtures::{self, Fixture};
        use hack_desktop_core::viewmodel::{AppModel, Event};
        let mut model = AppModel::new();
        let refresh = model.begin_refresh();
        assert!(model.finish_refresh(refresh, fixtures::snapshot(Fixture::Running)));
        model.apply(Event::Select("storefront".into()));
        let mut detail = model.detail().expect("storefront detail");
        assert!(super::logs_should_follow(&detail, None));
        assert!(super::logs_should_follow(&detail, Some("api")));
        detail
            .services
            .iter_mut()
            .find(|s| s.name == "api")
            .unwrap()
            .running = false;
        assert!(!super::logs_should_follow(&detail, Some("api")));
        assert!(super::logs_should_follow(&detail, Some("db")));
    }
}
