//! Only typed status and log records from our CLI reach the view.
//! A service string displayed from a log is never a command or a tmux target.
use crate::{project::Project, settings};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::VecDeque, path::Path};

pub fn safe(text: &str) -> String {
    text.chars()
        .filter_map(|ch| match ch {
            '\t' | '\n' | '\r' => Some(' '),
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => None,
            ch if ch.is_control() => None,
            _ => Some(ch),
        })
        .take(4096)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attachment {
    Tmux(String),
    Direct { service: String, container: String },
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Service {
    pub name: String,
    pub state: String,
    pub health: String,
    pub session: Option<Attachment>,
    pub log_instance: Option<String>,
    pub targetable: bool,
}
impl Service {
    pub fn running(&self) -> bool {
        matches!(self.state.as_str(), "running" | "ready")
    }
}

/// The wire shape also determines which actions and log formats are valid.
/// Only the classic Compose response carries a selectable project target.
#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
pub enum Backend {
    #[default]
    Compose,
    Native,
    Authored,
    Adopted,
    NotStarted,
}
impl Backend {
    pub fn label(self) -> &'static str {
        match self {
            Self::Compose | Self::NotStarted => "compose",
            Self::Native => "native",
            Self::Authored => "saved compose",
            Self::Adopted => "adopted compose",
        }
    }
    pub fn single_stream(self) -> bool {
        matches!(self, Self::Native | Self::Adopted)
    }
}

#[derive(Default)]
pub struct Snapshot {
    pub compose: Option<String>,
    pub adoption: Option<String>,
    pub direct: Option<String>,
    pub name: String,
    pub backend: Backend,
    pub status: String,
    pub services: Vec<Service>,
}

fn label<'a>(labels: &'a Value, key: &str) -> Option<&'a str> {
    if let Some(s) = labels.as_str() {
        return s
            .split(',')
            .filter_map(|part| part.split_once('='))
            .find_map(|(k, v)| (k == key).then_some(v));
    }
    labels.get(key)?.as_str()
}

fn tmux_target(labels: &Value) -> Option<String> {
    let field = |key: &str| label(labels, key);
    // Keep target selection literal. Never feed arbitrary formats, wildcards
    // or options from a Docker label into the terminal multiplexer.
    let valid = |s: &str| {
        !s.is_empty()
            && s.len() <= 128
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    };
    if field("hack.lifecycle.process")? != "true" || field("hack.lifecycle.backend")? != "tmux" {
        return None;
    }
    let session = field("hack.lifecycle.session")?;
    if !valid(session) {
        return None;
    }
    match field("hack.lifecycle.window") {
        None | Some("") => Some(format!("={session}")),
        Some(w) if valid(w) => Some(format!("={session}:={w}")),
        _ => None,
    }
}

#[derive(Deserialize)]
struct Row {
    #[serde(alias = "Service")]
    service: String,
    #[serde(alias = "State")]
    state: String,
    #[serde(default, alias = "Health")]
    health: Option<String>,
    #[serde(default, alias = "Labels")]
    labels: Value,
    #[serde(default)]
    container: Value,
    #[serde(rename = "dashboardShell")]
    shell: Option<String>,
}
#[derive(Deserialize)]
struct Rows {
    items: Vec<Row>,
    status: Option<String>,
    project: Option<String>,
    #[serde(rename = "composeProject")]
    compose: Option<String>,
    readiness: Option<String>,
}

#[derive(Deserialize)]
struct SavedService {
    service: String,
    status: String,
    health: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    services: Vec<SavedService>,
    compose_project: Option<String>,
    stopped: Option<bool>,
    pending: Option<bool>,
}

impl Rows {
    fn saved(data: Value, kind: Backend) -> Option<Self> {
        if data.get("items").is_some() {
            return None;
        }
        let saved: Saved = serde_json::from_value(data).ok()?;
        let status = match kind {
            Backend::Authored => {
                if !crate::compose::valid_project(saved.compose_project.as_deref()?) {
                    return None;
                }
                match (saved.pending?, saved.stopped?) {
                    (true, _) => "pending",
                    (_, true) => "stopped",
                    _ => "",
                }
            }
            Backend::Adopted => "",
            _ => return None,
        };
        let items = saved
            .services
            .into_iter()
            .map(|s| Row {
                service: s.service,
                state: s.status,
                health: s.health,
                labels: Value::Null,
                container: Value::Null,
                shell: None,
            })
            .collect();
        Some(Self {
            items,
            status: Some(status.into()),
            project: saved.compose_project,
            compose: None,
            readiness: None,
        })
    }
    fn parse(response: Value) -> Option<(Backend, Self)> {
        let (backend, doc) = match response.get("ok") {
            Some(Value::Bool(true)) => {
                let doc = response.get("data")?;
                let kind = if doc.get("services").is_some() && doc.get("items").is_none() {
                    Backend::Authored
                } else {
                    Backend::Native
                };
                (kind, doc.clone())
            }
            Some(_) => return None,
            None if response["owner"] == "legacy-compose" => (Backend::Adopted, response),
            None => (Backend::Compose, response),
        };
        let rows = match backend {
            Backend::Authored | Backend::Adopted => Self::saved(doc, backend)?,
            _ => serde_json::from_value(doc).ok()?,
        };
        Some((backend, rows))
    }
}

impl Snapshot {
    pub fn waiting_for_start(&self) -> bool {
        self.backend == Backend::NotStarted
            || (self.services.is_empty()
                && matches!(
                    (self.backend, self.status.as_str()),
                    (Backend::Native, "runtime_not_set_up" | "not_started")
                        | (Backend::Authored, "stopped")
                ))
    }

    /// A nonzero status never certifies a running service. Only a precise
    /// not-started diagnostic without validation errors offers initial up.
    pub fn not_started(bytes: &[u8], fallback: &str) -> Option<Self> {
        let reply: Value = serde_json::from_slice(bytes).ok()?;
        let error = &reply["error"];
        if reply["ok"] != false
            || error["code"] != "E_PROJECT_NOT_FOUND"
            || error["detail"] != serde_json::json!({"reason":"not_started"})
            || reply.get("data").is_some()
        {
            return None;
        }
        Some(Self {
            name: safe(fallback),
            backend: Backend::NotStarted,
            status: "not started".into(),
            ..Default::default()
        })
    }

    pub fn parse(bytes: &[u8], fallback: &str) -> Option<Self> {
        let doc: Value = serde_json::from_slice(bytes).ok()?;
        let key = doc
            .get("adoption")
            .and_then(Value::as_str)
            .filter(|k| super::child::valid_key(k))
            .map(str::to_owned);
        let direct = match doc.get("data").and_then(|data| data.get("dashboardDirect")) {
            Some(key) => Some(
                key.as_str()
                    .filter(|k| super::child::valid_key(k))?
                    .to_string(),
            ),
            None => None,
        };
        let (backend, rows) = Rows::parse(doc)?;
        if direct.is_some() && (backend != Backend::Native || key.is_some()) {
            return None;
        }
        let adoption = if backend == Backend::Adopted {
            key
        } else {
            None
        };
        let mut services = vec![];
        for row in rows.items {
            if row.service.is_empty()
                || row.service.len() > 256
                || row.service != safe(&row.service)
            {
                return None;
            }
            let session = match backend {
                Backend::Native
                    if row.state == "running" && crate::compose::service_name(&row.service) =>
                {
                    row.shell
                        .filter(|id| super::child::valid_key(id))
                        .map(|container| Attachment::Direct {
                            service: row.service.clone(),
                            container,
                        })
                }
                Backend::Compose => tmux_target(&row.labels).map(Attachment::Tmux),
                _ => None,
            };
            services.push(Service {
                targetable: (backend == Backend::Compose || adoption.is_some())
                    && crate::compose::service_name(&row.service)
                    && label(&row.labels, "hack.lifecycle.process") != Some("true"),
                // The container can still produce logs when a different
                // dependency is degraded and shell attachment is disabled.
                log_instance: row
                    .container
                    .as_str()
                    .filter(|id| direct.is_some() && super::child::valid_key(id))
                    .map(str::to_owned),
                name: row.service,
                state: safe(&row.state),
                health: safe(row.health.as_deref().unwrap_or_default()),
                session,
            });
        }
        services.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| b.running().cmp(&a.running()))
        });
        services.dedup_by(|a, b| {
            if a.name != b.name {
                return false;
            }
            b.targetable &= a.targetable;
            if backend == Backend::Native {
                // Ambiguous replicas cannot identify a single instance.
                b.session = None;
                b.log_instance = None;
            }
            true
        });
        let compose = rows
            .compose
            .as_ref()
            .filter(|name| backend == Backend::Compose && crate::compose::valid_project(name))
            .cloned();
        let name = rows
            .compose
            .or(rows.project)
            .unwrap_or_else(|| fallback.to_owned());
        let state = rows.readiness.or(rows.status).unwrap_or_default();
        Some(Self {
            compose,
            adoption,
            direct,
            name: safe(&name),
            backend,
            status: safe(&state),
            services,
        })
    }
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum Level {
    Info,
    Warn,
    Error,
    Debug,
}
impl Level {
    pub fn mask(self) -> u8 {
        1 << (self as u8)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
            Self::Debug => "debug",
        }
    }
}

#[derive(Debug)]
pub struct Entry {
    pub service: String,
    pub message: String,
    pub stamp: String,
    pub level: Level,
}

impl Entry {
    pub fn local(message: &str, level: Level) -> Self {
        Self {
            service: "hack".to_owned(),
            message: safe(message),
            stamp: String::new(),
            level,
        }
    }
    fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes == b"[oversized line omitted]" {
            return Some(Self::local("[oversized line omitted]", Level::Warn));
        }
        let event: Value = serde_json::from_slice(bytes).ok()?;
        let item = match event.get("type").and_then(Value::as_str) {
            Some("log") => event.get("entry")?,
            Some("notice" | "error") => {
                return Some(Self::local(
                    event
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("Log stream interrupted"),
                    Level::Warn,
                ));
            }
            _ => return None,
        };
        let field = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or("");
        let level = match field("level") {
            "error" | "fatal" => Level::Error,
            "warning" | "warn" => Level::Warn,
            "debug" | "trace" => Level::Debug,
            _ if field("stream") == "stderr" && field("level").is_empty() => Level::Warn,
            _ => Level::Info,
        };
        let mut message = safe(field("message"));
        if message.is_empty() {
            message = safe(field("raw"));
        }
        if let Some(fields) = item.get("fields").and_then(Value::as_object) {
            for (key, value) in fields {
                if message.len() > 4096 {
                    break;
                }
                if let Some(value) = value.as_str() {
                    message.push_str(&format!(" {}={}", safe(key), safe(value)));
                }
            }
        }
        if item.get("truncated") == Some(&Value::Bool(true)) {
            message.push_str(" …");
        }
        let ts = event
            .get("ts")
            .and_then(Value::as_str)
            .unwrap_or_else(|| field("timestamp"));
        let stamp = ts
            .get(11..19)
            .filter(|_| ts.as_bytes().get(10) == Some(&b'T'))
            .map(safe)
            .unwrap_or_default();
        Some(Self {
            service: safe(field("service")),
            message,
            stamp,
            level,
        })
    }
}

pub struct History {
    pub lines: VecDeque<Entry>,
    pub received: u64,
    max_entries: usize,
    pub max_lines: usize,
    pub tail: usize,
    bytes: usize,
}
const MAX_BYTES: usize = 8 * 1024 * 1024;

fn apply_options(path: &Path, values: &mut [usize; 3]) {
    let Some(data) = settings::read_regular(path, 1024 * 1024)
        .ok()
        .and_then(|s| serde_json::from_slice::<Value>(&s).ok())
    else {
        return;
    };
    let Some(logs) = data.pointer("/controlPlane/tui/logs") else {
        return;
    };
    for (key, value) in ["maxEntries", "maxLines", "historyTailStep"]
        .into_iter()
        .zip(values)
    {
        if let Some(count) = logs[key].as_u64().filter(|v| *v > 0) {
            *value = count.min(100_000) as usize;
        }
    }
}

impl History {
    pub fn new(project: &Project) -> Self {
        let mut cfg = [2000, 400, 200];
        if let Some(path) = settings::config_path() {
            apply_options(&path, &mut cfg);
        }
        apply_options(&project.dir.join("hack.config.json"), &mut cfg);
        Self::with_limits(cfg)
    }
    pub(super) fn with_limits([max_entries, max_lines, tail]: [usize; 3]) -> Self {
        Self {
            lines: VecDeque::new(),
            received: 0,
            max_entries,
            max_lines: max_lines.min(max_entries),
            tail: tail.min(max_entries),
            bytes: 0,
        }
    }
    pub fn add(&mut self, entry: Entry) {
        let cost = |e: &Entry| {
            e.service.len() + e.message.len() + e.stamp.len() + std::mem::size_of::<Entry>()
        };
        self.received = self.received.saturating_add(1);
        self.bytes += cost(&entry);
        self.lines.push_back(entry);
        while self.lines.len() > self.max_entries || self.bytes > MAX_BYTES {
            if let Some(e) = self.lines.pop_front() {
                self.bytes -= cost(&e);
            } else {
                break;
            }
        }
    }
    pub fn accept(&mut self, line: &[u8]) -> bool {
        let Some(entry) = Entry::parse(line) else {
            return false;
        };
        self.add(entry);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_empty_service_list_alone_cannot_confirm_shutdown() {
        for (pending, stopped, waiting) in [
            (false, true, true),
            (true, true, false),
            (true, false, false),
            (false, false, false),
        ] {
            let response = serde_json::json!({"ok":true,"data":{
                "composeProject":"orchard","pending":pending,"stopped":stopped,"services":[]
            }});
            let snapshot = Snapshot::parse(&serde_json::to_vec(&response).unwrap(), "app").unwrap();
            assert_eq!(snapshot.waiting_for_start(), waiting);
        }
    }

    #[test]
    fn parses_both_status_contracts_without_treating_failures_as_a_stopped_project() {
        assert!(Snapshot::parse(br#"{"ok":false,"items":[]}"#, "demo").is_none());
        let native=Snapshot::parse(br#"{"ok":true,"data":{"status":"pending","items":[{"service":"db","state":"running","health":null}]}}"#,"demo").unwrap();
        assert_eq!(native.status, "pending");
        assert_eq!(native.services[0].name, "db");
        let compose=Snapshot::parse(br#"{"composeProject":"test","items":[{"Service":"web","State":"exited"},{"Service":"web","State":"running"}]}"#,"demo").unwrap();
        assert_eq!(compose.backend, Backend::Compose);
        assert!(compose.services[0].running());
        assert_eq!(compose.services.len(), 1);
    }
    #[test]
    fn a_log_is_data_never_terminal_instructions() {
        assert_eq!(
            safe("\u{1b}]52;bad\u{7}\r\n\u{9b}\u{202e}abc"),
            "]52;bad  abc"
        );
        let mut history = History::with_limits([2, 8, 7]);
        for _ in 0..12 {
            assert!(history.accept(br#"{"type":"log","ts":"2026-10-15T12:13:14Z","entry":{"service":"db","level":"error","message":"fail\u001b[2J","fields":{"id":"17"}}}"#));
        }
        assert!(!history.accept(br#"{"type":"heartbeat"}"#));
        assert_eq!(history.lines.len(), 2);
        assert_eq!(history.lines[1].message, "fail[2J id=17");
        assert_eq!(history.lines[1].stamp, "12:13:14");
        assert_eq!(history.tail, 2);
    }
    #[test]
    fn tmux_targets_are_exact_and_bounded() {
        assert_eq!(tmux_target(&serde_json::json!("hack.lifecycle.process=true,hack.lifecycle.session=demo,hack.lifecycle.backend=tmux,hack.lifecycle.window=web")).as_deref(),Some("=demo:=web"));
        assert_eq!(
            tmux_target(
                &serde_json::json!({"hack.lifecycle.process":"true","hack.lifecycle.session":"two:*","hack.lifecycle.backend":"tmux"})
            ),
            None
        );
    }
}
