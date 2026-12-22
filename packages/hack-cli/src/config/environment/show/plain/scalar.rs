//! Preserve the YAML scalar style at the point of an explicit read. The
//! regular metadata parser loses the distinction between 001 and "001".
//! The former is a decimal number in the original CLI. The latter is text.
#[cfg(test)]
use super::Values;
use super::Yaml;
use crate::config::environment::yaml::{literal_control, metadata, metadata_text, style_text};
use saphyr_parser::{Event, Parser, ScalarStyle};
use std::collections::HashSet;

fn format(value: &Yaml, raw: &str, style: ScalarStyle) -> Option<String> {
    if raw.contains(literal_control) {
        let original = value.as_str()?;
        if style_text(original) != metadata_text(raw) {
            return None;
        }
        // Only the metadata pass preserves a literal BOM, and only the
        // scalar pass preserves the controls. Their other characters agree.
        return Some(
            original
                .chars()
                .zip(raw.chars())
                .map(|(a, b)| if literal_control(b) { b } else { a })
                .collect(),
        );
    }
    if let Some(original) = value.as_str()
        && original.contains('\u{feff}')
        && style_text(original) == raw
    {
        return Some(original.to_owned());
    }
    if style != ScalarStyle::Plain {
        return (value.as_str()? == raw).then(|| raw.to_owned());
    }
    let unsigned = raw.strip_prefix(['+', '-']).unwrap_or(raw);
    let number = match value {
        Yaml::String(s) if s == raw => {
            // The YAML metadata reader can return leading-zero decimals
            // and overflowing exponents as text. Bun parses both as JS
            // numbers. Bare Infinity, inf and NaN are ordinary strings.
            if !unsigned.bytes().any(|c| c.is_ascii_digit()) {
                return Some(s.clone());
            }
            match raw.parse::<f64>() {
                Ok(n) => n,
                Err(_) => return Some(s.clone()),
            }
        }
        Yaml::Number(_) if unsigned.starts_with("0b") => return Some(raw.to_owned()),
        Yaml::Number(n) => n.as_f64()?,
        Yaml::Bool(b) => return Some(b.to_string()),
        _ => return None,
    };
    Some(ryu_js::Buffer::new().format(number).to_owned())
}

/// The metadata reader has already rejected aliases, tags and duplicate
/// keys. Admit only its mapping shape here, and verify selected scalars in
/// both readers. A nested secure/reference field can never become a value.
pub(in crate::config::environment) fn visit(
    text: &str,
    keys: &[(&str, &str)],
    mut emit: impl FnMut(&str, &str, String) -> Option<()>,
) -> Option<()> {
    let wanted: HashSet<_> = keys.iter().copied().collect();
    let mut seen = 0;
    let doc = metadata(text)?;
    let mut path = Vec::new();
    let mut started = false;
    let styles = style_text(text);
    for event in Parser::new_from_str(&styles) {
        match event.ok()?.0 {
            Event::StreamStart | Event::StreamEnd | Event::DocumentEnd => {}
            Event::DocumentStart(_) if !started => started = true,
            Event::MappingStart(0, None) if path.len() < 4 => path.push(None),
            Event::MappingEnd => {
                if path.pop()?.is_some() {
                    return None;
                }
                if let Some(parent) = path.last_mut() {
                    parent.take()?;
                }
            }
            Event::Scalar(raw, style, 0, None) => {
                let next = path.last_mut()?;
                let Some(key) = next.take() else {
                    *next = Some(raw);
                    continue;
                };
                if let [Some(group), Some(scope), _] = path.as_slice()
                    && group == "values"
                    && wanted.contains(&(scope.as_ref(), key.as_ref()))
                {
                    let value = doc.get("values")?.get(scope.as_ref())?.get(key.as_ref())?;
                    let plain = format(value, &raw, style)?;
                    emit(scope.as_ref(), key.as_ref(), plain)?;
                    seen += 1;
                }
            }
            _ => return None,
        }
    }
    (started && path.is_empty() && seen == keys.len()).then_some(())
}

#[cfg(test)]
fn collect(text: &str, keys: &[(&str, &str)], out: &mut Values) -> Option<()> {
    visit(text, keys, |_, key, value| {
        out.insert(key.to_owned(), zeroize::Zeroizing::new(value))
            .is_none()
            .then_some(())
    })
}

#[test]
fn the_same_key_can_have_separate_winners_in_one_file() {
    let text = "values: {api: {PORT: '080'}, worker: {PORT: 080}, other: {PORT: 99}}";
    let mut seen = Vec::new();
    visit(
        text,
        &[("api", "PORT"), ("worker", "PORT")],
        |scope, key, value| {
            seen.push(format!("{scope}.{key}={value}"));
            Some(())
        },
    )
    .unwrap();
    assert_eq!(seen, ["api.PORT=080", "worker.PORT=80"]);
    assert!(
        visit(
            text,
            &[("api", "PORT"), ("absent", "PORT")],
            |_, _, _| Some(())
        )
        .is_none()
    );
}

#[test]
fn numeric_overflow_and_signed_bases_match_the_original_yaml_reader() {
    for (literal, expected) in [
        ("1e309", "Infinity"),
        ("-1e309", "-Infinity"),
        ("+.2e1000", "Infinity"),
        ("'1e309'", "1e309"),
        ("inf", "inf"),
        ("NaN", "NaN"),
        ("-0o10", "-8"),
        ("+0x10", "16"),
        ("-0x10", "-16"),
        ("-0b10", "-0b10"),
        ("a\u{feff}b", "a\u{feff}b"),
        ("a\u{e000}\u{feff}b", "a\u{e000}\u{feff}b"),
    ] {
        let mut values = Values::new();
        let document = format!("values:\n  global:\n    FIELD: {literal}\n");
        collect(&document, &[("global", "FIELD")], &mut values).unwrap();
        assert_eq!(values["FIELD"].as_str(), expected, "{literal}");
    }
}

#[test]
fn original_scalar_spelling_and_quoting_are_distinct() {
    let mut values = Values::new();
    let fields = [
        ("global", "CODE"),
        ("global", "NUMBER"),
        ("global", "BINARY"),
        ("global", "DECIMAL"),
        ("api", "CODE2"),
    ];
    collect("values:\n  global: {CODE: '001', NUMBER: 001, BINARY: 0b11, DECIMAL: 7.1}\n  api: {CODE2: \"01\"}\n",&fields,&mut values).unwrap();
    assert_eq!(values["CODE"].as_str(), "001");
    assert_eq!(values["NUMBER"].as_str(), "1");
    assert_eq!(values["BINARY"].as_str(), "0b11");
    assert_eq!(values["DECIMAL"].as_str(), "7.1");
    assert_eq!(values["CODE2"].as_str(), "01");
    assert!(
        collect(
            "values: {global: {X: {secure: hidden}}}",
            &[("global", "X")],
            &mut Values::new()
        )
        .is_none()
    );
}
