//! The editor presents numbered slots. A user can edit the text around a
//! slot but cannot change its name, scope, position in a list or contents.
use super::*;
use std::collections::BTreeMap;
use zeroize::Zeroizing;

fn slots(text: &str, project: bool) -> Option<privacy::Slots> {
    let slots = if project {
        privacy::json(text)?.1
    } else {
        privacy::yaml(text, true, &BTreeSet::new())?
    };
    (!slots.hidden).then_some(slots)
}

fn marker(number: usize, original: &str) -> String {
    let mut token = format!("\"[redacted:{number}]\"");
    for line in original.split_inclusive('\n') {
        if line.ends_with("\r\n") {
            token.push('\r');
        }
        if line.ends_with('\n') {
            token.push('\n');
        }
    }
    token
}

fn paths(text: &str, project: bool) -> Option<BTreeMap<usize, Vec<Value>>> {
    let value: Value = if project {
        serde_json::from_str(text).ok()?
    } else {
        let tree = serde_yaml_ng::from_str::<Yaml>(text).ok()?;
        serde_json::to_value(tree).ok()?
    };
    let mut result = BTreeMap::new();
    collect(&value, &mut vec![], &mut result)?;
    Some(result)
}

fn collect(
    value: &Value,
    path: &mut Vec<Value>,
    found: &mut BTreeMap<usize, Vec<Value>>,
) -> Option<()> {
    if path.len() > 96 {
        return None;
    }
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                path.push(json!(key));
                collect(child, path, found)?;
                path.pop();
            }
        }
        Value::Array(list) => {
            for (index, child) in list.iter().enumerate() {
                path.push(json!(index));
                collect(child, path, found)?;
                path.pop();
            }
        }
        Value::String(s) => {
            if let Some(number) = s
                .strip_prefix("[redacted:")
                .and_then(|s| s.strip_suffix(']'))
                .and_then(|s| s.parse::<usize>().ok())
                && found.insert(number, path.clone()).is_some()
            {
                return None;
            }
        }
        _ => {}
    }
    Some(())
}

pub(super) fn restore(original: &str, draft: &str, project: bool) -> Option<Zeroizing<String>> {
    let before = slots(original, project)?;
    let old = before.scrub(original)?;
    let expected = paths(&old, project)?;
    if expected.len() != before.spans.len() || paths(draft, project)? != expected {
        return None;
    }
    let mut input = draft;
    let mut output = Zeroizing::new(String::new());
    for (i, span) in before.spans.iter().enumerate() {
        let value = original.get(span.clone())?;
        let (left, right) = input.split_once(&marker(i + 1, value))?;
        output.push_str(left);
        output.push_str(value);
        input = right;
    }
    output.push_str(input);
    let new = slots(&output, project)?;
    (new.spans.len() == before.spans.len() && new.scrub(&output)? == draft).then_some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_cannot_move_or_turn_into_public_text() {
        let src = r#"{"oauth":{"password":"test"},"name":"first"}"#;
        let masked = r#"{"oauth":{"password":"[redacted:1]"},"name":"second"}"#;
        assert_eq!(
            *restore(src, masked, true).unwrap(),
            src.replace("first", "second")
        );
        assert!(restore(src, &masked.replace("password", "token"), true).is_none());
        assert!(restore(src, &masked.replace("password", "public"), true).is_none());
        assert!(restore(src, &masked.replace("[redacted:1]", "other"), true).is_none());
        let yaml = "services:\n  web:\n    environment:\n      PASSWORD: value\n    image: old\n";
        let masked = slots(yaml, false).unwrap().scrub(yaml).unwrap();
        assert_eq!(
            *restore(yaml, &masked.replace("old", "new"), false).unwrap(),
            yaml.replace("old", "new")
        );
        assert!(restore(yaml, &masked.replace("web:", "api:"), false).is_none());
    }
}
