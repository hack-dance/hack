//! Render Docker and lifecycle output in one hack.logs.v1 stream. Apply the
//! byte cap to the final entry, after each source has set its own fields.
use crate::{log_pipe, output, settings};
use serde_json::{Value, json};

pub(super) fn split(line: &str) -> Option<(&str, &str)> {
    let (service, payload) = line.split_once('|')?;
    Some((
        settings::trim(service),
        payload.strip_prefix(' ').unwrap_or(payload),
    ))
}

fn identity<'a>(raw: &'a str, project: Option<&str>) -> (&'a str, Option<&'a str>) {
    let name = project
        .and_then(|project| raw.strip_prefix(project))
        .and_then(|s| s.strip_prefix('-'))
        .unwrap_or(raw);
    if let Some((service, number)) = name.rsplit_once('-')
        && !number.is_empty()
        && number.bytes().all(|c| c.is_ascii_digit())
        && !service.contains(['\r', '\n', '\u{2028}', '\u{2029}'])
    {
        return (
            if service.is_empty() { name } else { service },
            Some(number),
        );
    }
    (name, None)
}

pub(in crate::compose) fn rewrite(line: &str, project: Option<&str>) -> String {
    let Some((prefix, payload)) = split(line) else {
        return line.into();
    };
    let (service, instance) = identity(prefix, project);
    let suffix = instance.map(|n| format!("#{n}")).unwrap_or_default();
    match project {
        Some(project) => format!("{project}/{service}{suffix} | {payload}"),
        None => format!("{service}{suffix} | {payload}"),
    }
}

pub(super) struct Records {
    pub project: String,
    pub branch: Option<String>,
    pub max: Option<usize>,
    pub follow: bool,
    pub window: super::window::Window,
}

impl Records {
    fn event(&self, kind: &str, ts: Option<&str>) -> Value {
        let mut event = json!({"type":kind, "ts":ts.map(str::to_owned).unwrap_or_else(output::now),
        "backend":"compose","project":self.project});
        if let Some(branch) = &self.branch {
            event["branch"] = branch.as_str().into();
        }
        event
    }

    pub fn start(&self, services: &[&str]) -> Value {
        let mut event = self.event("start", None);
        event["schema"] = "hack.logs.v1".into();
        event["follow"] = self.follow.into();
        self.window.event(&mut event);
        if !services.is_empty() {
            event["services"] = json!(services);
        }
        if let Some(max) = self.max {
            event["max_line_bytes"] = max.into();
        }
        event
    }

    fn entry(&self, line: &str, stderr: bool) -> Value {
        let mut entry = json!({"source":"compose","project":self.project,"raw":line,
        "stream":if stderr {"stderr"}else{"stdout"}});
        let payload = if let Some((prefix, payload)) = split(line).filter(|(s, _)| !s.is_empty()) {
            let (service, instance) = identity(prefix, Some(&self.project));
            if !service.is_empty() {
                entry["service"] = service.into();
            }
            if let Some(n) = instance {
                entry["instance"] = n.into();
            }
            payload
        } else {
            line
        };
        let (stamp, payload) = log_pipe::stamp_prefix(payload);
        if let Some(ts) = stamp {
            entry["timestamp"] = ts.into();
        }
        log_pipe::entry::payload(&mut entry, payload);
        entry
    }

    pub fn log(&self, line: &str, stderr: bool) -> Value {
        self.wrap(self.entry(line, stderr))
    }

    pub fn lifecycle(&self, record: &super::lifecycle::Record<'_>) -> Value {
        let mut entry = self.entry(
            &format!("{} | {}", record.service, record.message),
            record.stderr,
        );
        entry["message"] = record.message.into();
        entry["raw"] = record.message.into();
        entry["service"] = record.service.into();
        entry["timestamp"] = record.timestamp.into();
        self.wrap(entry)
    }

    fn wrap(&self, mut entry: Value) -> Value {
        if let Some(max) = self.max {
            for key in ["message", "raw"] {
                if let Value::String(text) = &mut entry[key]
                    && text.len() > max
                {
                    text.truncate(text.floor_char_boundary(max));
                    entry["truncated"] = true.into();
                    entry.as_object_mut().unwrap().remove("fields");
                }
            }
        }
        let mut event = self.event("log", entry.get("timestamp").and_then(Value::as_str));
        event["entry"] = entry;
        event
    }

    pub fn error(&self, message: &str) -> Value {
        let mut event = self.event("error", None);
        event["backend"] = "loki".into();
        event["message"] = message.into();
        event
    }

    pub fn end(&self, code: u8) -> Value {
        let mut event = self.event("end", None);
        event["reason"] = if code == 0 {
            "eof".into()
        } else {
            format!("exit:{code}").into()
        };
        event
    }
}
