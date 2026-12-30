use super::data::{Attachment, Backend, Entry, History, Level, Snapshot, safe};
use crate::project::Project;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Up,
    Down,
    Restart,
    Open,
}
impl Action {
    pub fn command(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Restart => "restart",
            Self::Open => "open",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Intent {
    None,
    Quit(u8),
    Refresh,
    Action(Action),
    Service(Action),
    Attach(Attachment),
}
#[derive(PartialEq, Eq)]
enum Pane {
    Services,
    Logs,
}

#[derive(PartialEq, Eq)]
pub enum ServiceOwner {
    Compose(String),
    Retained(String),
}

#[derive(PartialEq, Eq)]
pub struct ServiceTarget {
    pub owner: ServiceOwner,
    pub name: String,
}

pub struct View {
    pub snapshot: Snapshot,
    pub history: History,
    pub notice: String,
    pub log_notice: String,
    pub verified: bool,
    pub busy: Option<(Action, u64)>,
    pub pending: Option<(Action, ServiceTarget)>,
    pub active_service: Option<String>,
    pub following: bool,
    focus: Pane,
    selection: Option<String>,
    all: bool,
    offset: usize,
    paused_at: u64,
    query: String,
    editing: bool,
    levels: u8,
    collapse: bool,
    highlight: bool,
    color: bool,
    help: bool,
}

impl View {
    pub fn new(project: &Project) -> Self {
        Self::with_history(safe(project.label()), History::new(project))
    }

    fn with_history(name: String, history: History) -> Self {
        Self {
            snapshot: Snapshot {
                name,
                ..Default::default()
            },
            history,
            notice: "Reading services…".into(),
            log_notice: String::new(),
            verified: false,
            busy: None,
            pending: None,
            active_service: None,
            following: false,
            focus: Pane::Services,
            selection: None,
            all: true,
            offset: 0,
            paused_at: 0,
            query: String::new(),
            editing: false,
            levels: 0,
            collapse: true,
            highlight: true,
            color: std::env::var_os("NO_COLOR").is_none(),
            help: false,
        }
    }

    pub fn update(&mut self, next: Snapshot) {
        let choose_service = !self.verified
            || self.snapshot.backend != next.backend
            || self.snapshot.services.is_empty()
            || self
                .selection
                .as_ref()
                .is_some_and(|name| !next.services.iter().any(|s| &s.name == name));
        if let Some(name) = &self.selection
            && !next.services.iter().any(|s| &s.name == name)
        {
            self.selection = None;
            self.all = true;
        }
        // Native and adopted log streams bind to one admitted service. Follow a running
        // service initially and keep the user's choice across status refreshes.
        if next.backend.single_stream() && choose_service {
            self.selection = next
                .services
                .iter()
                .find(|s| s.running())
                .or_else(|| next.services.first())
                .map(|s| s.name.clone());
            self.all = self.selection.is_none();
        }
        self.snapshot = next;
        if !self.verified {
            self.notice.clear();
        }
        self.verified = true;
    }

    /// Only a typed Compose status can authorize a scoped action. Neither
    /// the header fallback nor a service label in a log is an identity.
    pub fn service_target(&self) -> Option<ServiceTarget> {
        let owner = match self.snapshot.backend {
            Backend::Compose => ServiceOwner::Compose(self.snapshot.compose.clone()?),
            Backend::Adopted => ServiceOwner::Retained(self.snapshot.adoption.clone()?),
            _ => return None,
        };
        let name = self.selection.as_ref()?;
        if !self.verified
            || !self
                .snapshot
                .services
                .iter()
                .any(|s| &s.name == name && s.targetable)
        {
            return None;
        }
        Some(ServiceTarget {
            owner,
            name: name.clone(),
        })
    }

    // After a restart or an attach, status must establish the current Direct
    // binding before we spend the one request to open a new log stream.
    pub fn ready_to_follow(&self, refreshing: bool) -> bool {
        self.verified
            && !(refreshing
                && (self.snapshot.backend == Backend::Adopted || self.snapshot.direct.is_some()))
    }

    pub fn log_source_changed(&self, next: &Snapshot) -> bool {
        let previous = &self.snapshot;
        next.backend != previous.backend
            || next.waiting_for_start() != previous.waiting_for_start()
            || next.name != previous.name
            || next.adoption != previous.adoption
            || next.direct != previous.direct
            || self
                .selected_instance(next)
                .is_some_and(|id| self.selected_instance(previous) != Some(id))
    }

    // An in-place Direct restart can keep both the project mapping and the
    // service name. Never use log identity to authorize a shell.
    fn selected_instance<'a>(&self, snapshot: &'a Snapshot) -> Option<&'a str> {
        let name = self.selection.as_ref()?;
        snapshot
            .services
            .iter()
            .find(|s| &s.name == name)?
            .log_instance
            .as_deref()
    }

    pub fn live_service(&self) -> Option<&str> {
        (self.snapshot.backend.single_stream())
            .then_some(self.selection.as_deref())
            .flatten()
    }

    fn selected_index(&self) -> usize {
        self.selection
            .as_ref()
            .and_then(|n| {
                self.snapshot
                    .services
                    .iter()
                    .position(|s| &s.name == n)
                    .map(|i| i + 1)
            })
            .unwrap_or(0)
    }

    pub fn scroll(&mut self, up: bool, amount: usize) {
        if self.focus == Pane::Services && !self.editing {
            let count = self.snapshot.services.len() + 1;
            let i = (self.selected_index() + if up { count - 1 } else { 1 }) % count;
            self.notice.clear();
            self.selection = i
                .checked_sub(1)
                .map(|index| self.snapshot.services[index].name.clone());
            self.all = self.selection.is_none();
            self.offset = 0;
        } else {
            if self.offset == 0 {
                self.paused_at = self.history.received;
            }
            self.offset = if up {
                let target = self.offset.saturating_add(amount);
                target.min(self.rows().take(target + 1).count().saturating_sub(1))
            } else {
                self.offset.saturating_sub(amount)
            };
        }
    }

    fn editing_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc => {
                self.editing = false;
                self.query.clear();
            }
            KeyCode::Enter => {
                self.editing = false;
                self.focus = Pane::Logs;
            }
            KeyCode::Backspace => {
                self.query.pop();
            }
            KeyCode::Char(c) if self.query.len() < 128 => {
                self.query.push_str(&safe(&c.to_string()))
            }
            _ => {}
        }
        self.offset = 0;
    }

    pub fn key(&mut self, key: KeyEvent) -> Intent {
        use KeyCode::*;
        let control = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::ALT);
        if control && key.code == Char('c') {
            return Intent::Quit(130);
        }
        if self.editing {
            self.editing_key(key.code);
            return Intent::None;
        }
        if key.code == Char('q') {
            return Intent::Quit(0);
        }
        if self.help {
            self.help = false;
            return Intent::None;
        }
        if key.code == Char('/') || control && key.code == Char('f') {
            self.editing = true;
            return Intent::None;
        }
        if control {
            return Intent::None;
        }
        match key.code {
            Char('?') => self.help = true,
            Char('x') | Esc if !self.query.is_empty() => {
                self.query.clear();
                self.offset = 0;
            }
            Esc if self.focus == Pane::Logs => self.focus = Pane::Services,
            Esc => return Intent::Quit(0),
            Tab | BackTab => {
                self.focus = if self.focus == Pane::Logs {
                    Pane::Services
                } else {
                    Pane::Logs
                }
            }
            Enter => self.focus = Pane::Logs,
            Up | Char('k') => self.scroll(true, 1),
            Down | Char('j') => self.scroll(false, 1),
            PageUp | PageDown => {
                self.focus = Pane::Logs;
                self.scroll(key.code == PageUp, 10);
            }
            Char('f') | End => {
                self.offset = 0;
                if !self.following {
                    return Intent::Refresh;
                }
            }
            Char('s') if self.selection.is_some() => {
                self.all = !self.all;
                self.offset = 0;
            }
            Char('h') => self.highlight = !self.highlight,
            Char('z') => {
                self.collapse = !self.collapse;
                self.offset = 0;
            }
            Char('0') => {
                self.levels = 0;
                self.offset = 0;
            }
            Char(c @ '1'..='4') => {
                self.levels ^= 1 << (c as u8 - b'1');
                self.offset = 0;
            }
            Char('g') | F(5) => return Intent::Refresh,
            Char('r' | 'o' | 'u' | 'd' | 'i' | 'R' | 'U' | 'D')
                if self.busy.is_some() || self.pending.is_some() =>
            {
                self.notice = "A project command is already running".into()
            }
            Char('r' | 'o' | 'u' | 'd' | 'i' | 'R' | 'U' | 'D') if !self.verified => {
                self.notice = "Refresh project status before running commands".into()
            }
            Char('r' | 'o' | 'd' | 'i' | 'R' | 'U' | 'D')
                if self.snapshot.backend == Backend::NotStarted =>
            {
                self.notice = "Press u to start the project first".into();
            }
            Char('R') => return Intent::Service(Action::Restart),
            Char('U') => return Intent::Service(Action::Up),
            Char('D') => return Intent::Service(Action::Down),
            Char('r') => return Intent::Action(Action::Restart),
            Char('o') => return Intent::Action(Action::Open),
            Char('u') => return Intent::Action(Action::Up),
            Char('d') => return Intent::Action(Action::Down),
            Char('i') => {
                if let Some(index) = self.selected_index().checked_sub(1)
                    && let Some(target) = &self.snapshot.services[index].session
                {
                    return Intent::Attach(target.clone());
                }
                self.notice = if self.snapshot.backend == Backend::Native {
                    "Select a running Direct VM service with shell support"
                } else {
                    "Select a service with a tmux lifecycle session"
                }
                .into();
            }
            _ => {}
        }
        Intent::None
    }

    fn color(&self, color: Color) -> Style {
        if self.color {
            Style::default().fg(color)
        } else {
            Style::default()
        }
    }
    fn bold(&self) -> Style {
        self.color(Color::Cyan).add_modifier(Modifier::BOLD)
    }
    fn border(&self, active: bool) -> Style {
        self.color(if active { Color::Cyan } else { Color::DarkGray })
    }

    pub fn draw(&self, f: &mut Frame<'_>) {
        let area = f.area();
        if area.width < 25 || area.height < 6 {
            f.render_widget(Paragraph::new("hack · enlarge window\nq quit"), area);
            return;
        }
        let [header, body, message, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area);
        let running = self
            .snapshot
            .services
            .iter()
            .filter(|s| s.running())
            .count();
        let count = if !self.verified {
            "status unavailable".into()
        } else if self.snapshot.waiting_for_start() {
            match self.snapshot.status.as_str() {
                "runtime_not_set_up" => "runtime not set up".into(),
                "stopped" => "stopped".into(),
                _ => "not started".into(),
            }
        } else {
            format!(
                "{running}/{} running  {}",
                self.snapshot.services.len(),
                self.snapshot.status
            )
        };
        let title = Line::from(vec![
            Span::styled(" hack ", self.bold()),
            Span::raw(format!(" {}  ", self.snapshot.name)),
            Span::styled(
                format!("{}  ", self.snapshot.backend.label()),
                self.color(Color::Blue),
            ),
            Span::raw(count),
        ]);
        f.render_widget(title, header);
        if self.help {
            f.render_widget(Paragraph::new(
                "Tab         switch panes\n↑ ↓         select service or scroll\n/ Ctrl-F    find text in logs\n1 2 3 4     filter info, warn, error, debug\n0 x         reset levels, clear text\nf s         follow latest, switch service scope\nz h         collapse repeats, highlight severity\ng           refresh status and logs\nu d r       start, stop, restart project\nU R         start, restart selected Compose service\nD           stop selected classic Compose service\no i         open URL, enter Direct VM shell or tmux\nq           quit").block(Block::bordered().title(" Keyboard · any key to return ")),body);
        } else if body.width >= 70 {
            let [left, right] = Layout::horizontal([
                Constraint::Length((area.width / 3).clamp(26, 42)),
                Constraint::Fill(1),
            ])
            .areas(body);
            self.draw_services(f, left);
            self.draw_logs(f, right);
        } else if self.focus == Pane::Services && !self.editing {
            self.draw_services(f, body);
        } else {
            self.draw_logs(f, body);
        }
        let status = if self.editing {
            format!(" Find  {}▏", self.query)
        } else if let Some((act, service)) = &self.pending {
            format!(
                " Checking {} before {} · q cancels",
                service.name,
                act.command()
            )
        } else if let Some((act, sec)) = self.busy {
            format!(
                " {}{} in progress · {sec}s   q closes the view and waits for the command",
                act.command(),
                self.active_service
                    .as_ref()
                    .map(|s| format!(" {s}"))
                    .unwrap_or_default()
            )
        } else if self.notice.is_empty() && !self.log_notice.is_empty() {
            format!(" {}", self.log_notice)
        } else if self.notice.is_empty() {
            format!(
                " {}  {}{}{}",
                if self.following {
                    "following"
                } else {
                    "logs stopped"
                },
                if self.offset > 0 { "paused   " } else { "" },
                if self.levels == 0 {
                    String::new()
                } else {
                    format!(
                        "[{}]  ",
                        [Level::Info, Level::Warn, Level::Error, Level::Debug]
                            .into_iter()
                            .filter(|l| l.mask() & self.levels != 0)
                            .map(Level::label)
                            .collect::<Vec<_>>()
                            .join(" ")
                    )
                },
                if self.query.is_empty() {
                    String::new()
                } else {
                    format!("find  {}", self.query)
                }
            )
        } else if self.verified && self.snapshot.direct.is_some() && !self.log_notice.is_empty() {
            format!(" {} · {}", self.notice, self.log_notice)
        } else {
            format!(" {}", self.notice)
        };
        f.render_widget(Line::styled(status, self.color(Color::Yellow)), message);
        let hint = if self.editing {
            " Enter apply   Esc clear"
        } else if self.verified && self.snapshot.waiting_for_start() {
            " q quit   ? keys   u start project   g refresh"
        } else if self.snapshot.adoption.is_some()
            && self.service_target().is_some()
            && area.width >= 65
        {
            " q quit   ? keys   U start service   R restart service"
        } else if self.snapshot.backend == Backend::Compose
            && self.service_target().is_some()
            && area.width >= 68
        {
            " q quit   ? keys   U start service   D stop service   R restart service"
        } else if area.width >= 96 {
            " q quit   ? keys   Tab panes   / find   f follow   u up   d down   r restart   o open   i attach"
        } else if area.width >= 60 {
            " q quit   ? keys   Tab panes   / find   f follow   g refresh"
        } else {
            " q quit  ? keys  Tab panes"
        };
        f.render_widget(Line::from(hint), footer);
    }

    fn draw_services(&self, f: &mut Frame<'_>, area: Rect) {
        let mut items = vec![ListItem::new(if self.snapshot.backend.single_stream() {
            "All history"
        } else {
            "All services"
        })];
        for service in &self.snapshot.services {
            let state = if service.health.is_empty() {
                service.state.clone()
            } else {
                format!("{} · {}", service.state, service.health)
            };
            let tone = if service.health == "unhealthy" {
                Color::Red
            } else if service.running() {
                Color::Green
            } else {
                Color::Yellow
            };
            items.push(ListItem::new(vec![
                Line::from(service.name.as_str()),
                Line::styled(format!("  {state}"), self.color(tone)),
            ]));
        }
        let panel = List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(self.border(self.focus == Pane::Services))
                    .title(" Services "),
            )
            .highlight_style(self.bold().add_modifier(Modifier::REVERSED))
            .highlight_symbol("› ");
        f.render_stateful_widget(
            panel,
            area,
            &mut ListState::default().with_selected(Some(self.selected_index())),
        );
    }
    /// Anchor a paused viewport to the last raw event. New arrivals (including
    /// duplicate or filtered events) must never shift what the reader sees.
    /// Eviction remains bounded even while paused.
    fn rows(&self) -> impl Iterator<Item = (&Entry, usize)> {
        let service = self.selection.as_ref().filter(|_| !self.all);
        let newer = if self.offset == 0 {
            0
        } else {
            self.history.received.saturating_sub(self.paused_at) as usize
        };
        let query = self.query.to_lowercase();
        let mut reverse = self
            .history
            .lines
            .iter()
            .rev()
            .skip(newer)
            .filter(move |e| {
                service.is_none_or(|s| s == &e.service || e.service == "hack")
                    && (self.levels == 0 || e.level.mask() & self.levels != 0)
                    && (query.is_empty()
                        || e.message.to_lowercase().contains(&query)
                        || e.service.to_lowercase().contains(&query))
            })
            .peekable();
        std::iter::from_fn(move || {
            let entry = reverse.next()?;
            let mut count = 1;
            if self.collapse {
                while reverse.peek().is_some_and(|other| {
                    other.message == entry.message
                        && other.service == entry.service
                        && other.level == entry.level
                }) {
                    count += 1;
                    reverse.next();
                }
            }
            Some((entry, count))
        })
    }

    fn draw_logs(&self, f: &mut Frame<'_>, area: Rect) {
        let width = area.width.saturating_sub(2) as usize;
        let service = self.selection.as_ref().filter(|_| !self.all);
        let title = service
            .map(|name| format!(" Logs · {name} "))
            .unwrap_or_else(|| " Logs ".into());
        let block = Block::bordered()
            .title(title)
            .border_style(self.border(self.focus == Pane::Logs || self.editing));
        let mut rows = vec![];
        for (entry, count) in self.rows().skip(self.offset) {
            let style = if self.highlight {
                self.color(match entry.level {
                    Level::Error => Color::Red,
                    Level::Warn => Color::Yellow,
                    Level::Debug => Color::DarkGray,
                    Level::Info => Color::Reset,
                })
            } else {
                Style::default()
            };
            let mut spans = vec![];
            if width >= 68 && !entry.stamp.is_empty() {
                spans.push(Span::styled(
                    format!("{} ", entry.stamp),
                    self.color(Color::DarkGray),
                ));
            }
            if !entry.service.is_empty() && service.is_none() {
                spans.push(Span::styled(
                    format!("{}  ", entry.service),
                    self.color(Color::Cyan),
                ));
            }
            if count > 1 {
                spans.push(Span::styled(format!("×{count} "), self.color(Color::Blue)));
            }
            spans.push(Span::styled(entry.message.as_str(), style));
            rows.push(Line::from(spans));
            if rows.len()
                >= self
                    .history
                    .max_lines
                    .min(area.height.saturating_sub(2) as usize)
            {
                break;
            }
        }
        rows.reverse();
        if rows.is_empty() {
            rows.push(Line::styled(
                if !self.query.is_empty() || self.levels != 0 {
                    "No matching entries"
                } else if self.offset > 0 {
                    "Start of log history · f resumes"
                } else if self.verified && self.snapshot.waiting_for_start() {
                    "Logs appear after startup"
                } else {
                    "Waiting for logs…"
                },
                self.color(Color::DarkGray),
            ));
        }
        f.render_widget(Paragraph::new(rows).block(block), area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_follow_waits_for_status_then_rebinds_only_the_selected_instance() {
        let mut view = View::with_history("app".into(), History::with_limits([7, 7, 7]));
        let snapshot = |first: &str, second: &str| {
            let doc = serde_json::json!({"ok":true,"data":{
                "backend":"native", "dashboardDirect":"a".repeat(64),
                "items":[{"service":"api","state":"running","container":first.repeat(64),"dashboardShell":first.repeat(64)},
                         {"service":"web","state":"running","container":second.repeat(64),"dashboardShell":second.repeat(64)}]
            }});
            Snapshot::parse(&serde_json::to_vec(&doc).unwrap(), "app").unwrap()
        };
        assert!(!view.ready_to_follow(false));
        view.update(snapshot("b", "c"));
        assert_eq!(view.live_service(), Some("api"));
        assert!(!view.ready_to_follow(true));
        assert!(view.ready_to_follow(false));
        assert!(!view.log_source_changed(&snapshot("b", "c")));
        assert!(!view.log_source_changed(&snapshot("b", "d")));
        let mut degraded = snapshot("b", "c");
        degraded.services[1].state = "exited".into();
        for service in &mut degraded.services {
            service.session = None;
        }
        assert!(!view.log_source_changed(&degraded));
        view.update(degraded);
        let attach = KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE);
        assert_eq!(view.key(attach), Intent::None);
        assert!(!view.log_source_changed(&snapshot("b", "c")));
        assert!(view.log_source_changed(&snapshot("d", "c")));
        view.update(snapshot("d", "c"));
        assert!(!view.log_source_changed(&snapshot("d", "c")));

        view.notice = "restart finished".into();
        view.log_notice = "Logs unavailable · f to reconnect".into();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(102, 26)).unwrap();
        terminal.draw(|frame| view.draw(frame)).unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(text.contains("restart finished · Logs unavailable · f to reconnect"));
        assert_eq!(
            view.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE)),
            Intent::Refresh
        );
        view.snapshot.direct = None;
        assert!(view.ready_to_follow(true));
        view.snapshot.backend = Backend::Adopted;
        assert!(!view.ready_to_follow(true));
    }

    #[test]
    fn native_shell_uses_only_one_current_running_binding() {
        let key = "a".repeat(64);
        let row = |state: &str, id: &str| serde_json::json!({"service":"web","state":state,"dashboardShell":id});
        let value = |items: Vec<serde_json::Value>| {
            let doc = serde_json::json!({"ok":true,"data":{"backend":"native","items":items}});
            Snapshot::parse(&serde_json::to_vec(&doc).unwrap(), "app").unwrap()
        };
        let mut view = View::with_history("app".into(), History::with_limits([7, 7, 7]));
        let attach = KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE);
        view.update(value(vec![row("running", &key)]));
        assert_eq!(
            view.key(attach),
            Intent::Attach(Attachment::Direct {
                service: "web".into(),
                container: key.clone()
            })
        );
        view.verified = false;
        assert_eq!(view.key(attach), Intent::None);
        for rows in [
            vec![row("running", "short")],
            vec![row("running", &key), row("running", &key)],
            vec![row("stopped", &key)],
            vec![serde_json::json!({"service":"web","state":"running","container":key})],
        ] {
            view.update(value(rows));
            assert_eq!(view.key(attach), Intent::None);
        }
    }

    #[test]
    fn retained_targets_require_a_verified_service_and_the_same_generation() {
        let mut view = View::with_history("app".into(), History::with_limits([7, 7, 7]));
        let status = |pin: &str| {
            let reply = serde_json::json!({"owner":"legacy-compose","services":[{"service":"web","status":"running"}],"adoption":pin});
            Snapshot::parse(&serde_json::to_vec(&reply).unwrap(), "app").unwrap()
        };
        view.update(status("unsafe"));
        assert!(view.service_target().is_none());
        view.update(status(&"a".repeat(64)));
        let target = view.service_target().unwrap();
        assert_eq!(target.name, "web");
        assert!(matches!(&target.owner,ServiceOwner::Retained(key) if key==&"a".repeat(64)));
        view.update(status(&"a".repeat(64)));
        assert!(view.service_target().as_ref() == Some(&target));
        view.update(status(&"b".repeat(64)));
        assert!(view.service_target().as_ref() != Some(&target));
        view.verified = false;
        assert!(view.service_target().is_none());
    }

    #[test]
    fn pause_tracks_the_reader_across_filters_repeats_and_eviction() {
        let mut view = View::with_history("app".into(), History::with_limits([7, 7, 7]));
        view.focus = Pane::Logs;
        view.levels = Level::Info.mask();
        for s in ["first", "second", "second", "third"] {
            view.history.add(Entry::local(s, Level::Info));
        }
        view.scroll(true, 1);
        let top = |v: &View| {
            v.rows()
                .nth(v.offset)
                .map(|(entry, count)| (entry.message.clone(), count))
        };
        assert_eq!(top(&view), Some(("second".to_owned(), 2)));
        view.history.add(Entry::local("noise", Level::Debug));
        for s in ["third", "fourth", "fifth"] {
            view.history.add(Entry::local(s, Level::Info));
        }
        assert_eq!(top(&view), Some(("second".to_owned(), 2)));
        view.scroll(false, 1);
        assert_eq!(top(&view), Some(("fifth".to_owned(), 1)));
        view.scroll(true, 10);
        assert_eq!(top(&view), Some(("second".to_owned(), 2)));
    }
}
