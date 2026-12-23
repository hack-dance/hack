use super::*;

fn relative(s: &str) -> Option<String> {
    let path = literal(s)?;
    (!path.is_empty() && !path.starts_with(['~', '/']) && !path.contains(['\\', '\r', '\n', ':']))
        .then_some(path)
}
/// Compose paths are POSIX paths even on a host with other separators.
/// Reject any parent that escapes the base rather than resolving it.
pub(crate) fn inside(path: &str) -> Option<String> {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "." | "" => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    Some(if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    })
}
pub(super) fn map(value: &Value, src: &str, dest: &str, fields: &mut Fields) -> Option<Value> {
    let src = pointer(src, "build");
    let dest = pointer(dest, "build");
    let mut edits = Vec::new();
    let context = if let Some(s) = value.as_str() {
        edits.push(("", "context", "compose_short_build_context"));
        s
    } else {
        if value
            .as_object()?
            .keys()
            .any(|k| !matches!(k.as_str(), "context" | "target" | "dockerfile"))
        {
            return None;
        }
        if let Some(c) = value.get("context") {
            edits.push(("", "", "exact"));
            edits.push(("context", "context", "compose_build_context_rebased"));
            c.as_str()?
        } else {
            edits.push(("", "", "compose_build_context_default"));
            "."
        }
    };
    let mut build = json!({"context":inside(&format!(".hack/{}",relative(context)?))?});
    if let Some(raw) = value.get("dockerfile") {
        let path = relative(raw.as_str()?)?;
        if path.ends_with('/') {
            return None;
        }
        let normalized = inside(&path)?;
        if normalized == "." {
            return None;
        }
        edits.push((
            "dockerfile",
            "dockerfile",
            if normalized == raw.as_str()? {
                "exact"
            } else {
                "compose_build_path_literal"
            },
        ));
        build["dockerfile"] = json!(normalized);
    }
    if let Some(raw) = value.get("target") {
        let target = raw.as_str()?;
        if target.is_empty()
            || target.len() > 63
            || !target.as_bytes()[0].is_ascii_alphanumeric()
            || !target
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
        {
            return None;
        }
        edits.push(("target", "target", "exact"));
        build["target"] = raw.clone();
    }
    let at = |base: &str, key: &str| {
        if key.is_empty() {
            base.to_owned()
        } else {
            pointer(base, key)
        }
    };
    for (from, to, code) in edits {
        fields.mark(COMPOSE, &at(&src, from), &at(&dest, to), code, false);
    }
    Some(build)
}
