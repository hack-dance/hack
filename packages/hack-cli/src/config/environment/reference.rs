//! Storing an external reference never invokes its provider.
use super::*;
const USAGE: &str = "Usage: hack env set --ref KEY=<reference>, for example hack env set --ref API_TOKEN=op://vault/item/field";

pub(super) fn arguments(cmd: &Invocation) -> Result<(&str, &str), &'static str> {
    if cmd.flag("secret") || cmd.flag("value-stdin") || cmd.flag("allow-secret-argv") {
        return Err(
            "--ref stores a reference, not a value, so it cannot be combined with --secret, --value-stdin or --allow-secret-argv.",
        );
    }
    let typed = cmd.value("@key").unwrap_or_default();
    let (key, reference) = match cmd.value("@value") {
        Some(value) => (typed, value),
        None => typed.split_once('=').ok_or(USAGE)?,
    };
    let key = settings::trim(key);
    if key.is_empty() || reference.is_empty() {
        return Err(USAGE);
    }
    Ok((key, reference))
}

/// Documents may name providers newer than this CLI. Preserve the opaque
/// reference and its sensitivity. A write or a provider invocation still
/// requires the provider-specific validation below.
pub(in crate::config) fn provider(value: &str) -> Option<&str> {
    let (name, tail) = value.split_once(':')?;
    (value.len() <= 1024
        && !value.chars().any(|c| c.is_ascii_control())
        && name.as_bytes().first()?.is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && !settings::space(tail.chars().next()?))
    .then_some(name)
}

pub(super) fn validate(value: &str) -> Result<(), &'static str> {
    if value.len() > 1024
        || value.chars().any(|c| c.is_ascii_control())
        || !value
            .strip_prefix("op:")
            .and_then(|s| s.chars().next())
            .is_some_and(|c| !settings::space(c))
    {
        return Err(
            "it must be <provider>:<reference> on one printable line, with a provider this version knows (op)",
        );
    }
    let Some(rest) = value.strip_prefix("op://") else {
        return Err("a 1Password reference must start with op://");
    };
    if rest.chars().any(char::is_control) {
        return Err("a 1Password reference must be one printable line");
    }
    let path = if let Some((path, query)) = rest.split_once('?') {
        if !matches!(
            query.strip_prefix("attribute="),
            Some("otp" | "type" | "value" | "title" | "id" | "purpose" | "section")
        ) {
            return Err(
                "a 1Password reference may end with one ?attribute=<name>, where the name is otp, type, value, title, id, purpose or section",
            );
        }
        path
    } else {
        rest
    };
    if !matches!(path.split('/').count(), 3 | 4) {
        return Err(
            "a 1Password reference must be op://<vault>/<item>/<field> or op://<vault>/<item>/<section>/<field>",
        );
    }
    if path
        .split('/')
        .any(|part| part.is_empty() || part.len() > 255)
    {
        return Err("each part of a 1Password reference must be 1 to 255 bytes");
    }
    Ok(())
}
