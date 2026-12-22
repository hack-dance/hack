//! Lifecycle refusals describe only the compiler's pointer, never a value.
//! Keep the same bounded UTF-16 display and escaping as the JS command.
use hack_config_compiler::Diagnostic;

pub(crate) fn portable(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes.iter().enumerate().all(|(index, c)| {
            c.is_ascii_alphabetic() || *c == b'_' || index != 0 && c.is_ascii_digit()
        })
}

fn shown(name: &str) -> String {
    let mut out = String::from("\"");
    let mut units = name.encode_utf16();
    for c in char::decode_utf16(units.by_ref().take(128)) {
        match c {
            Ok(c @ ' '..='~') if c != '"' && c != '\\' => out.push(c),
            _ => {
                let code = c
                    .map(u32::from)
                    .unwrap_or_else(|e| e.unpaired_surrogate().into());
                out.push_str(&format!("\\u{{{code:x}}}"));
            }
        }
    }
    if units.next().is_some() {
        out.push('…');
    }
    out.push('"');
    out
}

pub(super) fn refusal(diagnostic: &Diagnostic) -> Option<String> {
    if diagnostic.code != "invalid_environment_key" || !diagnostic.pointer.starts_with('/') {
        return None;
    }
    let (location, key) = diagnostic.pointer.rsplit_once('/')?;
    if !location.ends_with("/environment") {
        return None;
    }
    let name = key.replace("~1", "/").replace("~0", "~");
    if portable(name.as_bytes()) {
        return None;
    }
    Some(format!(
        "Project configuration sets environment variable {} at {}, which is not a portable name (letters, digits and _, not starting with a digit). Rename it in the project configuration. Values omitted.",
        shown(&name),
        shown(location)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn display_escapes_controls_and_cuts_at_128_utf16_units() {
        assert_eq!(shown("a\n\"\\💠"), r#""a\u{a}\u{22}\u{5c}\u{1f4a0}""#);
        assert!(shown(&format!("{}💠", "a".repeat(127))).ends_with("\\u{d83d}…\""));
        assert!(!shown(&"a".repeat(128)).contains('…'));
    }
}
