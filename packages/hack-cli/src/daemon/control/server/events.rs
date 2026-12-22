//! Read only Docker event actions. No command, labels or environment values
//! enter metrics or the daemon log. A burst schedules one full refresh.
use crate::{
    output,
    process::{self, Kind, Task},
    settings,
};
use serde_json::Value;
use std::time::{Duration, Instant};

#[derive(Default, Clone)]
pub(super) struct Counts {
    pub seen: u64,
    pub relevant: u64,
    pub coalesced: u64,
    pub last: Option<String>,
}
impl Counts {
    fn record(&mut self, line: &[u8]) -> bool {
        let Ok(Value::Object(event)) = serde_json::from_slice::<Value>(line) else {
            return false;
        };
        let raw = event
            .get("Action")
            .or_else(|| event.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let action = raw
            .split(':')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        self.seen += 1;
        if matches!(
            action.as_str(),
            "attach"
                | "commit"
                | "copy"
                | "detach"
                | "exec_create"
                | "exec_detach"
                | "exec_die"
                | "exec_start"
                | "export"
                | "resize"
                | "top"
        ) {
            return false;
        }
        self.relevant += 1;
        self.last = Some(output::now());
        true
    }
}

pub(super) struct Watcher {
    task: Option<Task>,
    next: Instant,
    started: Instant,
    failures: u32,
    line: Vec<u8>,
    oversized: bool,
    dirty: Option<Instant>,
}
impl Watcher {
    pub fn new() -> Option<Self> {
        let disable = settings::var("HACK_DAEMON_DISABLE_DOCKER_EVENTS")?;
        if matches!(
            disable.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ) {
            return None;
        }
        let now = Instant::now();
        Some(Self {
            task: None,
            next: now,
            started: now,
            failures: 0,
            line: vec![],
            oversized: false,
            dirty: None,
        })
    }
    fn defer(&mut self) {
        self.task = None;
        self.line.clear();
        self.oversized = false;
        if self.started.elapsed() >= Duration::from_secs(30) {
            self.failures = 0
        }
        self.next =
            Instant::now() + Duration::from_millis((200_u64 << self.failures.min(8)).min(30000));
        self.failures = self.failures.saturating_add(1);
    }
    pub fn poll(&mut self, counts: &mut Counts) -> bool {
        let now = Instant::now();
        if self.task.is_none() && now >= self.next {
            self.started = now;
            let mut cmd = process::tool("docker");
            cmd.args([
                "events",
                "--filter",
                "type=container",
                "--format",
                "{{json .}}",
            ]);
            match Task::start(&mut cmd, Kind::Follow) {
                Ok(task) => self.task = Some(task),
                Err(_) => self.defer(),
            }
        }
        if let Some(task) = &mut self.task {
            let result = task.poll_stream(|err, part| {
                if !err && let Some(bytes) = part {
                    for &byte in bytes {
                        if byte == b'\n' {
                            if !self.oversized && counts.record(&self.line) {
                                if self.dirty.is_some() {
                                    counts.coalesced += 1
                                } else {
                                    self.dirty = Some(now)
                                }
                            }
                            self.line.clear();
                            self.oversized = false;
                        } else if self.line.len() < 65536 {
                            self.line.push(byte)
                        } else {
                            self.oversized = true
                        }
                    }
                }
                Ok(())
            });
            if self.started.elapsed() >= Duration::from_secs(30) && self.failures > 0 {
                self.failures = 0;
                self.dirty.get_or_insert(now);
            }
            if !matches!(result, Ok(None)) {
                if self.failures == 0 {
                    self.dirty.get_or_insert(now);
                }
                self.defer()
            }
        }
        if self
            .dirty
            .is_some_and(|then| then.elapsed() >= Duration::from_millis(150))
        {
            self.dirty = None;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ignore_noisy_actions_and_refresh_on_health_or_unknown() {
        let mut counts = Counts::default();
        for line in [
            r#"{"Action":"exec_create: run"}"#,
            r#"{"status":"ATTACH"}"#,
            "malformed",
        ] {
            assert!(!counts.record(line.as_bytes()));
        }
        for line in [
            r#"{"Action":"health_status: healthy"}"#,
            r#"{"status":"die"}"#,
            "{}",
        ] {
            assert!(counts.record(line.as_bytes()));
        }
        assert_eq!((counts.seen, counts.relevant), (5, 3));
    }
}
