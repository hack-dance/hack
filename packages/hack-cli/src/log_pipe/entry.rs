//! Structured fields shared by the native and Compose hack.logs.v1 streams.
//! A non-object payload is ordinary text. A nested value stays in raw only.
use crate::settings;
use serde_json::Value;

fn level(value: &Value) -> Option<&'static str> {
    if let Some(v) = value.as_str() {
        return Some(match settings::trim(v).to_ascii_lowercase().as_str() {
            "warn" | "warning" => "warn",
            "debug" => "debug",
            "error" | "fatal" | "panic" => "error",
            _ => "info",
        });
    }
    value.as_f64().map(|n| {
        if n >= 50. {
            "error"
        } else if n >= 40. {
            "warn"
        } else if n >= 30. {
            "info"
        } else {
            "debug"
        }
    })
}

pub(crate) fn payload(entry: &mut Value, payload: &str) {
    entry["message"] = payload.into();
    if settings::trim(payload).starts_with('{')
        && let Ok(Value::Object(mut record)) =
            serde_json::from_str::<Value>(settings::trim(payload))
    {
        if let Some(text) = ["msg", "message"]
            .into_iter()
            .find_map(|key| record.get(key)?.as_str())
        {
            entry["message"] = text.into();
        }
        if let Some(value) = ["level", "lvl", "severity"]
            .into_iter()
            .find_map(|key| level(record.get(key)?))
        {
            entry["level"] = value.into();
        }
        record.retain(|key, value| {
            if matches!(
                key.as_str(),
                "level"
                    | "lvl"
                    | "severity"
                    | "msg"
                    | "message"
                    | "ts"
                    | "time"
                    | "timestamp"
                    | "__proto__"
            ) {
                return false;
            }
            match value {
                Value::String(_) => true,
                Value::Number(n) => {
                    let Some(n) = n.as_f64() else { return false };
                    *value = Value::String(ryu_js::Buffer::new().format(n).to_owned());
                    true
                }
                Value::Bool(_) => {
                    *value = Value::String(value.to_string());
                    true
                }
                _ => false,
            }
        });
        if !record.is_empty() {
            entry["fields"] = Value::Object(record);
        }
    }
}
