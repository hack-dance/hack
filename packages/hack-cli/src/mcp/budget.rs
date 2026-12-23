//! The wire limit includes both copies of a tool result and JSON escaping.
//! Prefer complete structured events over duplicated log text on overflow.
use super::CATALOG;
use serde::Serialize;
use serde_json::{Value, json};
use std::io::{self, Write};

const LIMIT: usize = 19 * 512 * 1024;
const TEXT: usize = 256 * 1024;
struct Preview(Vec<u8>);
impl Write for Preview {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.0.len() + b.len() > LIMIT {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.0.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn bytes(v: &(impl Serialize + ?Sized), nested: bool) -> usize {
    let wire = serde_json::to_vec(v).unwrap();
    if nested {
        serde_json::to_vec(std::str::from_utf8(&wire).unwrap())
            .unwrap()
            .len()
            - 2
    } else {
        wire.len()
    }
}

/// Per-character sizes from JSON string encoding. The surrounding quotes
/// cancel when measuring a replacement for an empty string.
fn prefix(s: &str, left: &mut usize, nested: bool) -> String {
    for (i, c) in s.char_indices() {
        let size = match c {
            '"' | '\\' => {
                if nested {
                    4
                } else {
                    2
                }
            }
            '\n' | '\r' | '\t' | '\x08' | '\x0c' => {
                if nested {
                    3
                } else {
                    2
                }
            }
            '\x00'..='\x1f' => {
                if nested {
                    7
                } else {
                    6
                }
            }
            _ => c.len_utf8(),
        };
        if size > *left {
            return s[..i].to_owned();
        }
        *left -= size;
    }
    s.to_owned()
}

fn note(log: bool) -> &'static str {
    CATALOG[if log { "logCut" } else { "resultCut" }]
        .as_str()
        .unwrap()
}

fn cut(payload: &Value, budget: usize, nested: bool) -> Value {
    let events = payload["data"]["events"].as_array();
    let log = events.is_some();
    let command = prefix(
        payload["command"].as_str().unwrap(),
        &mut (budget / 8),
        nested,
    );
    let mut out = json!({"command":command,"ok":payload["ok"],"exitCode":payload["exitCode"],"stdout":"","stderr":format!("{}\n",note(log)),"outputTruncated":true});
    for key in ["timedOut", "error", "spawned"] {
        if let Some(v) = payload.get(key) {
            out[key] = v.clone();
        }
    }
    if log {
        let mut data = json!({"events":[],"count":0});
        for (k, v) in payload["data"].as_object().unwrap() {
            if k != "events" && k != "count" {
                data[k] = v.clone();
            }
        }
        out["data"] = data;
    }
    let mut left = budget.saturating_sub(bytes(&out, nested) + 64);
    let stderr = payload["stderr"].as_str().unwrap();
    let stdout = payload["stdout"].as_str().unwrap();
    let reserve = left
        .min(16384)
        .min(bytes(stderr, nested) - bytes("", nested));
    left -= reserve;
    if let Some(events) = events {
        let mut kept = vec![];
        for event in events {
            let cost = bytes(event, nested) + 1;
            if cost > left {
                break;
            }
            left -= cost;
            kept.push(event.clone());
        }
        if kept.len() != events.len() && payload["ok"] == true {
            out["data"]["cutoff"] = json!({"bound":"bytes","limit":if nested{TEXT}else{LIMIT}});
        }
        out["data"]["count"] = json!(kept.len());
        out["data"]["events"] = Value::Array(kept);
    } else {
        out["stdout"] = Value::String(prefix(stdout, &mut left, nested));
    }
    left += reserve;
    let mut message = prefix(stderr, &mut left, nested);
    if !message.is_empty() && !message.ends_with('\n') {
        message.push('\n');
    }
    message.push_str(note(log));
    message.push('\n');
    out["stderr"] = Value::String(message);
    if log {
        out["stdout"] = Value::String(prefix(stdout, &mut left, nested));
    }
    out
}
fn answer(ok: bool, text: String) -> Value {
    let mut out = json!({"content":[{"type":"text","text":text}],"structuredContent":{}});
    if !ok {
        out["isError"] = json!(true);
    }
    out
}

pub(super) fn bound(payload: Value) -> Value {
    let ok = payload["ok"] == true;
    let structured = bytes(&payload, false);
    if structured < LIMIT {
        let mut preview = Preview(Vec::new());
        if serde_json::to_writer_pretty(&mut preview, &payload).is_ok() {
            let mut out = answer(ok, String::from_utf8(preview.0).unwrap());
            if bytes(&out, false) + structured <= LIMIT + 2 {
                out["structuredContent"] = payload;
                return out;
            }
        }
    }
    let text = cut(&payload, TEXT, true);
    let mut out = answer(ok, text.to_string());
    let remaining = LIMIT.saturating_sub(bytes(&out, false));
    if structured <= remaining {
        out["structuredContent"] = payload;
        return out;
    }
    let bounded = cut(&payload, remaining, false);
    if bytes(&bounded, false) <= remaining {
        out["structuredContent"] = bounded;
        return out;
    }
    let fallback = json!({"ok":ok,"command":"","exitCode":payload["exitCode"],"stdout":"","stderr":format!("{}\n",note(payload["data"]["events"].is_array())),"outputTruncated":true});
    let mut answer = answer(ok, fallback.to_string());
    answer["structuredContent"] = fallback;
    answer
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_escaping_and_utf8_prefixes() {
        let example = "猫\u{0004}\t\n\r\x0c\x08🌐\"\\test";
        for nested in [false, true] {
            let n = bytes(example, nested) - bytes("", nested);
            for mut left in 0..=n {
                let before = left;
                let text = prefix(example, &mut left, nested);
                assert_eq!(before - left, bytes(&text, nested) - bytes("", nested));
                if before == n {
                    assert_eq!(text, example);
                }
            }
        }
    }
    #[test]
    fn truncation_keeps_complete_events_and_failure_semantics() {
        for ok in [true, false] {
            let data = json!({"events":[{"type":"log"},{"type":"log","text":"🌐".repeat(512)}],"count":2,"cutoff":null});
            let raw = json!({"command":"hack logs","stdout":"x".repeat(2048),"stderr":"","ok":ok,"exitCode":1,"data":data});
            let reduced = cut(&raw, 1024, false);
            assert!(bytes(&reduced, false) <= 1024);
            assert_eq!(reduced["data"]["count"], 1);
            assert_eq!(reduced["data"]["cutoff"].is_object(), ok);
            assert_eq!(reduced["ok"], ok);
        }
    }
}
