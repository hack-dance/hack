//! The interactive project terminal. One writer owns the screen. All actions
//! use the same executable and absolute checkout, including after a refresh.
mod child;
pub(crate) use child::Request;
mod data;
pub(crate) mod planet;
mod view;

use crate::process::{Kind, QuitSignals, Task};
use crate::{cli::Invocation, output, project::Project};
use crossterm::{
    event::{self, Event, KeyEventKind},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use data::{Attachment, Backend, Entry, Level, Snapshot};
use ratatui::{DefaultTerminal, backend::CrosstermBackend};
use signal_hook::consts::signal::SIGINT;
use std::{
    env,
    io::{self, IsTerminal},
    path::Path,
    process::{Command, ExitCode},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
use view::{Action, Intent, ServiceOwner, ServiceTarget, View};

// Own each transition as soon as it succeeds. A failed terminal size query,
// drawing error or unwinding panic must also give the caller back their tty.
// Avoid installing a process-wide panic hook in a worker that reads guest data.
struct ScreenMode {
    raw: bool,
    alternate: bool,
}

impl ScreenMode {
    fn enter() -> io::Result<Self> {
        Self::with_input(true)
    }

    fn with_input(raw: bool) -> io::Result<Self> {
        if raw {
            terminal::enable_raw_mode()?;
        }
        let mut mode = Self {
            raw,
            alternate: false,
        };
        execute!(io::stdout(), EnterAlternateScreen)?;
        mode.alternate = true;
        Ok(mode)
    }

    fn restore(&mut self) -> io::Result<()> {
        let mut result = Ok(());
        if self.raw {
            result = terminal::disable_raw_mode();
            self.raw = result.is_err();
        }
        if self.alternate {
            let leave = execute!(io::stdout(), LeaveAlternateScreen);
            self.alternate = leave.is_err();
            result = result.and(leave);
        }
        result
    }
}

impl Drop for ScreenMode {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

struct Dashboard<'a> {
    exe: &'a Path,
    project: &'a Project,
    start: Option<&'a Path>,
    view: View,
    status: Option<Task>,
    logs: Option<Task>,
    log_service: Option<String>,
    action: Option<Task>,
    refresh: Instant,
    request_logs: bool,
}

impl<'a> Dashboard<'a> {
    fn new(cmd: &'a Invocation, exe: &'a Path, project: &'a Project) -> Self {
        Self {
            exe,
            project,
            start: if cmd.value("project").is_some() {
                None
            } else {
                Project::input_start(cmd)
            },
            view: View::new(project),
            status: None,
            logs: None,
            log_service: None,
            action: None,
            refresh: Instant::now(),
            request_logs: true,
        }
    }

    fn current(&self) -> bool {
        // A named registration can be replaced without moving the directory.
        // A new checkout can also appear between --path and its former root.
        self.project.unchanged()
            && self.start.is_none_or(|start| {
                Project::discover(start, false).as_ref().ok() == Some(self.project)
            })
    }

    fn command(&self, command: &str) -> io::Result<Command> {
        if !self.current() {
            return Err(io::Error::other("checkout changed"));
        }
        let mut cmd = Command::new(self.exe);
        child::arguments(
            &mut cmd,
            command,
            self.view.snapshot.adoption.as_deref(),
            self.view.snapshot.direct.as_deref(),
        );
        cmd.current_dir(&self.project.root)
            .args(["--no-interactive", command, "--path"])
            .arg(&self.project.root)
            .env("NO_COLOR", "1");
        Ok(cmd)
    }

    // The adopted observer holds the same exclusive lease as status
    // and service changes. Close our reader before requesting that lease.
    fn refresh_status(&mut self) {
        if self.view.snapshot.backend == Backend::Adopted {
            self.logs = None;
            self.view.following = false;
            self.request_logs = true;
        }
        self.refresh = Instant::now();
    }

    fn request_service(&mut self, action: Action) {
        let Some(target) = self.view.service_target() else {
            self.view.notice = match self.view.snapshot.backend {
                Backend::Native => "Native controls the whole project. Use u, d or r",
                Backend::Authored | Backend::Adopted => "Use u, d or r for the whole project",
                _ => "Select a Compose service first",
            }
            .into();
            return;
        };
        // A status read that started before this keypress cannot authorize it.
        if matches!(target.owner, ServiceOwner::Retained(_)) && action == Action::Down {
            self.view.notice = "Use d to stop the whole adopted project".into();
            return;
        }
        self.status = None;
        self.view.pending = Some((action, target));
        self.refresh_status();
    }

    fn start_action(&mut self, action: Action, target: Option<ServiceTarget>) {
        if !self.view.verified || self.action.is_some() {
            return;
        }
        if action != Action::Open || self.view.snapshot.backend == Backend::Adopted {
            // Finish our own observations before asking a writer to take over.
            self.status = None;
            self.logs = None;
            self.view.following = false;
            self.request_logs = true;
        }
        let start = || {
            let mut cmd = self.command(action.command())?;
            if action == Action::Up {
                cmd.arg("--detach");
            }
            if let Some(target) = &target {
                match &target.owner {
                    ServiceOwner::Compose(project) => {
                        cmd.args(["--target", "local", "--expect-compose-project", project]);
                        if action == Action::Down {
                            cmd.arg("--service");
                        }
                    }
                    ServiceOwner::Retained(expected) => {
                        if self.view.snapshot.adoption.as_ref() != Some(expected)
                            || !matches!(action, Action::Up | Action::Restart)
                        {
                            return Err(io::Error::other("adopted project changed"));
                        }
                    }
                }
                cmd.arg(&target.name);
            }
            Task::start(&mut cmd, Kind::Action)
        };
        match start() {
            Ok(task) => {
                self.status = None;
                self.action = Some(task);
                self.view.busy = Some((action, 0));
                self.view.active_service = target.map(|s| s.name);
                self.view.notice.clear();
            }
            Err(_) => self.unavailable("Could not start the selected project command"),
        }
    }

    fn action_event(&mut self) -> io::Result<bool> {
        let (Some(task), Some((action, prior))) = (&mut self.action, self.view.busy) else {
            return Ok(false);
        };
        let seconds = task.elapsed().as_secs();
        let mut changed = seconds != prior;
        self.view.busy = Some((action, seconds));
        let finished = task.poll(|err, line| {
            if !line.is_empty() {
                self.view.history.add(Entry::local(
                    &String::from_utf8_lossy(line),
                    if err { Level::Warn } else { Level::Info },
                ));
                changed = true;
            }
        })?;
        if let Some(ok) = finished {
            let service = self.view.active_service.take();
            self.view.notice = format!(
                "{}{} {}",
                action.command(),
                service
                    .as_ref()
                    .map(|s| format!(" {s}"))
                    .unwrap_or_default(),
                if ok { "finished" } else { "failed · see logs" }
            );
            self.action = None;
            self.view.busy = None;
            self.refresh = Instant::now();
            if matches!(action, Action::Up | Action::Restart | Action::Down) {
                self.logs = None;
                self.view.following = false;
                self.request_logs = service.is_some() || action != Action::Down;
            }
            return Ok(true);
        }
        Ok(changed)
    }

    fn start_follow(&mut self) -> io::Result<()> {
        if !self.view.verified
            || self.action.is_some()
            || (self.view.snapshot.backend == Backend::Adopted && self.status.is_some())
        {
            return Ok(());
        }
        let service = self.view.live_service();
        if service != self.log_service.as_deref() {
            // Cancel the previous read group before opening another. A
            // service switch must not leave one background reader per row.
            self.log_service = service.map(str::to_owned);
            self.logs = None;
            self.view.following = false;
            self.request_logs = true;
            self.view.log_notice.clear();
        }
        if self.logs.is_some() || !self.request_logs {
            return Ok(());
        }
        self.request_logs = false;
        let backend = self.view.snapshot.backend;
        if self.view.snapshot.waiting_for_start() {
            self.view.log_notice = "Press u to start the project".into();
            return Ok(());
        }
        if backend.single_stream() && self.log_service.is_none() {
            self.view.log_notice = "Select a service for live logs".into();
            return Ok(());
        }
        let Ok(mut cmd) = self.command("logs") else {
            self.unavailable("Project changed · status unavailable");
            return Ok(());
        };
        let tail = self.view.history.tail;
        if backend != Backend::Adopted {
            cmd.arg("--json");
        }
        cmd.args(["--follow", "--tail"]).arg(
            if backend == Backend::Native {
                tail.min(1000)
            } else {
                tail
            }
            .to_string(),
        );
        if let Some(service) = self.log_service.as_deref() {
            // A service obtained from runtime output cannot become an option.
            cmd.arg("--").arg(service);
        }
        let kind = if self.view.snapshot.adoption.is_some() {
            Kind::RetainedFollow
        } else {
            Kind::Follow
        };
        let mut logs = Task::start(&mut cmd, kind)?;
        if self.view.snapshot.adoption.is_some() {
            logs.allow_lease_cleanup();
        }
        self.logs = Some(logs);
        self.view.following = true;
        self.view.log_notice.clear();
        Ok(())
    }

    fn follow_event(&mut self) -> io::Result<bool> {
        let Some(logs) = &mut self.logs else {
            return Ok(false);
        };
        let mut changed = false;
        let done = logs.poll(|err, line| {
            if self.view.snapshot.backend == Backend::Adopted {
                if let Some(service) = &self.log_service {
                    let mut entry = Entry::local(
                        &String::from_utf8_lossy(line),
                        if err { Level::Warn } else { Level::Info },
                    );
                    entry.service = service.clone();
                    self.view.history.add(entry);
                    changed = true;
                }
            } else if !err {
                changed |= self.view.history.accept(line);
            }
        })?;
        if let Some(ok) = done {
            self.view.following = false;
            self.logs = None;
            self.view.log_notice = if ok {
                "Log stream closed · f to follow again"
            } else {
                "Logs unavailable · f to reconnect"
            }
            .into();
            return Ok(true);
        }
        Ok(changed)
    }

    fn unavailable(&mut self, message: &str) {
        self.view.verified = false;
        self.view.pending = None;
        self.logs = None;
        self.status = None;
        self.request_logs = true;
        self.view.following = false;
        self.view.snapshot.services.clear();
        self.view.notice = message.into();
        self.refresh = Instant::now() + Duration::from_secs(2);
    }

    fn status_event(&mut self) -> io::Result<bool> {
        if self.action.is_some()
            || (self.view.snapshot.backend == Backend::Adopted && self.logs.is_some())
        {
            return Ok(false);
        }
        if self.status.is_none() && Instant::now() >= self.refresh {
            let Ok(mut cmd) = self.command("ps") else {
                self.unavailable("Project changed · status unavailable");
                return Ok(true);
            };
            let mut status = Task::start(cmd.arg("--json"), Kind::Status)?;
            if self.view.snapshot.adoption.is_some() {
                status.allow_lease_cleanup();
            }
            self.status = Some(status);
        }
        let Some(task) = &mut self.status else {
            return Ok(false);
        };
        let result = task.poll(|_, _| {})?;
        if result.is_none() && task.elapsed() < Duration::from_secs(15) {
            return Ok(false);
        }
        let next = match task.exit_status().and_then(|code| code.code()) {
            Some(0) => task
                .document()
                .and_then(|bytes| Snapshot::parse(bytes, self.project.label())),
            Some(1) => task
                .completed_output()
                .and_then(|bytes| Snapshot::not_started(bytes, self.project.label())),
            _ => None,
        };
        self.status = None;
        self.refresh = Instant::now() + Duration::from_secs(2);
        let pending = self.view.pending.take();
        if let Some(next) = next {
            if next.backend != self.view.snapshot.backend
                || next.waiting_for_start() != self.view.snapshot.waiting_for_start()
                || next.name != self.view.snapshot.name
                || next.adoption != self.view.snapshot.adoption
                || next.direct != self.view.snapshot.direct
            {
                self.logs = None;
                self.log_service = None;
                self.view.following = false;
                self.request_logs = true;
                self.view.log_notice.clear();
            }
            self.view.update(next);
            if let Some((action, target)) = pending {
                if self.view.service_target().as_ref() == Some(&target) {
                    self.start_action(action, Some(target));
                } else {
                    self.view.notice = "Service or project changed · nothing ran".into();
                }
            }
        } else {
            self.unavailable("Status unavailable · g retries");
        }
        Ok(true)
    }

    /// Once the screen is restored, a read can be canceled. A user-requested
    /// action is still its own outcome. Wait and drain it, never launch it again.
    fn finish(&mut self, signal: &AtomicUsize, code: u8) -> io::Result<u8> {
        self.logs = None;
        self.status = None;
        let mut exit = code;
        if let Some(mut task) = self.action.take() {
            output::diagnostic("Waiting for the project command to finish. Ctrl-C interrupts it.");
            // A keyboard interrupt in raw mode did not raise a process signal.
            // Consume it once, then forward each later signal while draining.
            let mut keyboard = (code == 130).then_some(SIGINT);
            loop {
                let received = signal.swap(0, Ordering::Relaxed);
                if received != 0 {
                    exit = 128 + received as u8;
                    task.signal_owned_group(received as i32);
                    keyboard = None;
                } else if let Some(interrupt) = keyboard.take() {
                    task.signal_owned_group(interrupt);
                }
                if let Some(ok) = task.poll(|_, _| {})? {
                    if !ok && exit == 0 {
                        return Ok(1);
                    }
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
        Ok(exit)
    }
}

fn event_within(delay: Duration) -> io::Result<Option<Event>> {
    if event::poll(delay)? {
        event::read().map(Some)
    } else {
        Ok(None)
    }
}
/// An attachment stays in the foreground process group. Keep an
/// independent copy of the cooked attributes in case its client is stopped
/// before it can restore the terminal itself.
struct CookedTty(libc::termios);

impl CookedTty {
    fn save() -> io::Result<Self> {
        let mut state = std::mem::MaybeUninit::uninit();
        // SAFETY: the descriptor is the terminal in cooked mode after restore.
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, state.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(unsafe { state.assume_init() }))
    }
}
impl Drop for CookedTty {
    fn drop(&mut self) {
        // SAFETY: this is the same controlling terminal and a saved termios.
        while unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.0) } != 0 {
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                break;
            }
        }
    }
}

fn attach(
    dashboard: &Dashboard<'_>,
    target: &Attachment,
    signal: &AtomicUsize,
) -> io::Result<bool> {
    let _tty = CookedTty::save()?;
    if signal.load(Ordering::Relaxed) != 0 || !dashboard.current() {
        return Ok(false);
    }
    let mut command = match target {
        Attachment::Tmux(name) => {
            let mut command = crate::process::tool("tmux");
            if env::var_os("TMUX").is_some_and(|v| !v.is_empty()) {
                command.arg("switch-client");
            } else {
                command.args(["attach", "-d"]);
            }
            command.arg("-t").arg(name);
            command
        }
        Attachment::Direct { service, container } => {
            let mut command = Command::new(dashboard.exe);
            command
                .current_dir(&dashboard.project.root)
                .args([child::SHELL, container, "exec", "--path"])
                .arg(&dashboard.project.root)
                .args([service.as_str(), "--", "/bin/sh"]);
            command
        }
    };
    let mut child = command.spawn()?;
    let mut interrupted = None;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.success()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
            Ok(None) => {}
        }
        let seen = signal.load(Ordering::Relaxed);
        if seen != 0 {
            if let Some(start) = interrupted {
                if Instant::now().duration_since(start) > Duration::from_secs(1) {
                    let _ = child.kill();
                    child.wait()?;
                    return Ok(false);
                }
            } else {
                // SAFETY: only the unreaped foreground client is ours.
                unsafe { libc::kill(child.id() as i32, seen as i32) };
                interrupted = Some(Instant::now());
            }
        }
        thread::sleep(Duration::from_millis(30));
    }
}

fn screen(
    dashboard: &mut Dashboard<'_>,
    signal: &AtomicUsize,
    mode: &mut ScreenMode,
) -> io::Result<u8> {
    let mut terminal = DefaultTerminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut dirty = true;
    loop {
        let seen = signal.load(Ordering::Relaxed);
        if seen != 0 {
            return Ok(128 + seen as u8);
        }
        dirty |= dashboard.status_event()?;
        dashboard.start_follow()?;
        dirty |= dashboard.follow_event()?;
        dirty |= dashboard.action_event()?;
        if dirty {
            terminal.draw(|f| dashboard.view.draw(f))?;
            dirty = false;
        }
        let busy = dashboard.action.is_some() || dashboard.status.is_some();
        let event = match event_within(Duration::from_millis(if busy { 20 } else { 80 })) {
            Ok(Some(event)) => event,
            Ok(None) => continue,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        match event {
            Event::Resize(_, _) => dirty = true,
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                dirty = true;
                match dashboard.view.key(key) {
                    Intent::Quit(code) => return Ok(code),
                    Intent::Action(action) => dashboard.start_action(action, None),
                    Intent::Service(action) => dashboard.request_service(action),
                    Intent::Refresh => {
                        dashboard.refresh_status();
                        dashboard.request_logs = true;
                        dashboard.view.notice.clear();
                    }
                    Intent::Attach(target) => {
                        // Give the foreground client sole access to terminal input.
                        drop(terminal);
                        mode.restore()?;
                        dashboard.logs = None;
                        dashboard.status = None;
                        dashboard.view.following = false;
                        dashboard.request_logs = true;
                        let result = attach(dashboard, &target, signal);
                        if signal.load(Ordering::Relaxed) != 0 {
                            return Ok(0);
                        }
                        *mode = ScreenMode::enter()?;
                        terminal = DefaultTerminal::new(CrosstermBackend::new(io::stdout()))?;
                        dashboard.view.notice = if matches!(result, Ok(true)) {
                            "Returned from interactive session"
                        } else {
                            "Interactive attach failed"
                        }
                        .into();
                        dashboard.refresh = Instant::now();
                    }
                    Intent::None => {}
                }
            }
            _ => {}
        }
    }
}

fn interact(cmd: &Invocation, exe: &Path, project: &Project) -> io::Result<ExitCode> {
    let signals = QuitSignals::listen()?;
    // Declare mode last so it drops before a pending action on unwind.
    let mut dashboard = Dashboard::new(cmd, exe, project);
    let mut mode = ScreenMode::enter()?;
    let result = screen(&mut dashboard, &signals.status, &mut mode);
    let restored = mode.restore();
    let finished = dashboard.finish(&signals.status, result.as_ref().copied().unwrap_or(1));
    let signaled = signals.status.load(Ordering::Relaxed);
    if signaled != 0 {
        return Ok(ExitCode::from(128 + signaled as u8));
    }
    result?;
    restored?;
    finished.map(ExitCode::from)
}

pub fn run(cmd: &Invocation, exe: &Path) -> io::Result<ExitCode> {
    if cmd.flag("no-interactive") || !io::stdout().is_terminal() || !io::stdin().is_terminal() {
        output::diagnostic("ERROR: TUI requires a TTY. Run this from an interactive terminal.");
        return Ok(ExitCode::FAILURE);
    }
    let selection = if cmd.value("project").is_some() {
        Project::select_direct(cmd).ok_or_else(|| {
            Project::select(cmd)
                .err()
                .unwrap_or("Project registration changed. Select the checkout again.")
        })
    } else {
        Project::select(cmd)
    };
    let project = match selection {
        Ok(p) => p,
        Err(message) => {
            output::diagnostic(&format!("ERROR: {message}"));
            return Ok(ExitCode::FAILURE);
        }
    };
    // Keep registry maintenance outside the terminal and before the first
    // status request. A candidate cannot import its caller's registration.
    if cmd.value("project").is_none()
        && !crate::settings::pending_candidate()
        && crate::inputs::absent(&project.root.join(".dev"))
        && let Some(doc) = crate::compose::Compose::settings(&project, &project.root)
    {
        let _ = crate::project::registration::touch_branch(&project, &doc);
    }
    match interact(cmd, exe, &project) {
        Ok(code) => Ok(code),
        Err(_) => {
            output::diagnostic(
                "ERROR: Could not update the dashboard. Check your terminal and selected project.",
            );
            Ok(ExitCode::FAILURE)
        }
    }
}
