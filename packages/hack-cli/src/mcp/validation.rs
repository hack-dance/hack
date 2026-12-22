//! Validate against the very schemas returned by tools/list. Never pass
//! additional keys through to an argument builder or repeat caller values in
//! a refusal. Field order in a Zod error follows the schema declaration order.
use super::{CATALOG, budget};
use regex_automata::meta::Regex;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::LazyLock};

fn record_patterns(schema: &Value, patterns: &mut BTreeMap<String, Regex>) {
    if let Some(pattern) = schema["pattern"].as_str() {
        patterns
            .entry(pattern.into())
            .or_insert_with(|| Regex::new(pattern).expect("generated MCP pattern"));
    }
    if let Some(items) = schema.get("items") {
        record_patterns(items, patterns);
    }
}
static PATTERNS: LazyLock<BTreeMap<String, Regex>> = LazyLock::new(|| {
    let mut patterns = BTreeMap::new();
    for tool in CATALOG["tools"].as_array().unwrap() {
        for schema in tool["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .values()
        {
            record_patterns(schema, &mut patterns);
        }
    }
    patterns
});

fn accepts(schema: &Value, v: &Value) -> bool {
    match schema["type"].as_str() {
        Some("string") => v.as_str().is_some_and(|s| {
            !s.contains('\0')
                && schema["maxLength"]
                    .as_u64()
                    .is_none_or(|limit| s.encode_utf16().count() <= limit as usize)
                && schema["pattern"]
                    .as_str()
                    .is_none_or(|pattern| PATTERNS[pattern].is_match(s))
                && schema["enum"]
                    .as_array()
                    .is_none_or(|variants| variants.contains(v))
        }),
        Some("integer") => v.as_f64().is_some_and(|n| {
            n.fract() == 0.
                && schema["exclusiveMinimum"]
                    .as_f64()
                    .is_none_or(|min| n > min)
                && schema["minimum"].as_f64().is_none_or(|min| n >= min)
                && schema["maximum"].as_f64().is_none_or(|max| n <= max)
        }),
        Some("boolean") => v.is_boolean(),
        Some("array") => v.as_array().is_some_and(|items| {
            items.len() >= schema["minItems"].as_u64().unwrap_or(0) as usize
                && items.iter().all(|item| accepts(&schema["items"], item))
        }),
        _ => false,
    }
}

pub(super) fn arguments(name: &str, input: Option<&Value>) -> Result<Value, Value> {
    let Some((index, tool)) = CATALOG["tools"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .find(|(_, tool)| tool["name"] == name)
    else {
        return Err(untyped(CATALOG["unknownTool"].as_str().unwrap()));
    };
    let schema = &tool["inputSchema"];
    let mut args = json!({});
    let mut rejected = Vec::new();
    let malformed = input.is_some_and(|v| !v.is_object());
    if !malformed {
        for field in CATALOG["fields"][index].as_array().unwrap() {
            let key = field.as_str().unwrap();
            let definition = &schema["properties"][key];
            match input.and_then(|i| i.get(key)) {
                None if schema["required"]
                    .as_array()
                    .is_none_or(|keys| !keys.contains(field)) => {}
                Some(value) if accepts(definition, value) => {
                    args[key] = if definition["type"] == "integer" {
                        json!(value.as_f64().unwrap() as u64)
                    } else {
                        value.clone()
                    };
                }
                _ => rejected.push(key),
            }
        }
        if rejected.is_empty() {
            return Ok(args);
        }
    }
    let subject = if rejected.is_empty() {
        "Invalid arguments.".to_owned()
    } else {
        format!("Invalid arguments: {}.", rejected.join(", "))
    };
    let message = format!(
        r#"{subject} Identifiers must match ^[A-Za-z0-9][A-Za-z0-9_.-]*$ (branches may also contain "/"); limits must be positive integers within their documented ceiling."#
    );
    Err(refusal("invalid_arguments", Some(message)))
}

pub(super) fn refusal(reason: &str, custom: Option<String>) -> Value {
    let entry = &CATALOG["refusals"][reason];
    let message = custom
        .as_deref()
        .unwrap_or_else(|| entry["message"].as_str().unwrap());
    budget::bound(
        json!({"ok":false,"command":"","exitCode":1,"stdout":"","stderr":message,"spawned":false,
        "error":{"code":entry["code"],"reason":reason,"message":message}}),
    )
}
pub(super) fn untyped(message: &str) -> Value {
    json!({"isError":true,"content":[{"type":"text","text":message}]})
}
