//! A branch owns a copy of the project's route namespaces. Never pass
//! unrelated sites through to that copy. If a label would be left without
//! a site, defer the request for the existing usage diagnostic.
use super::{Hosts, plain, settings};
use hack_config_compiler::MAX_INPUT_BYTES;
use indexmap::{IndexMap, IndexSet};
use std::fmt::Write;

pub(super) struct Branch<'a> {
    slug: &'a str,
    bases: Vec<String>,
    text: String,
}

pub(crate) fn site_label(key: &str) -> bool {
    key == "caddy"
        || key
            .strip_prefix("caddy_")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn managed_stem(dev: &str) -> Option<&str> {
    if let Some(base) = dev.strip_suffix(".hack") {
        return Some(base);
    }
    let (base, tld) = dev.rsplit_once(".hack.")?;
    (!tld.is_empty() && tld.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')).then_some(base)
}

/// The generated override contains all labels of each changed service.
/// Admit ordinary route and proxy label scalars whose YAML is unambiguous.
pub(in crate::compose::run) fn scalar(text: &str) -> Option<String> {
    if text.starts_with("{{upstreams")
        && text.ends_with("}}")
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" {}:./-".contains(&b))
    {
        return serde_json::to_string(text).ok();
    }
    if settings::trim(text) != text
        || text.contains(": ")
        || !text
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" _./:,-".contains(&b))
    {
        return None;
    }
    if text.contains(',')
        || text.ends_with(':')
        || matches!(
            text.to_ascii_lowercase().as_str(),
            "yes" | "no" | "true" | "false" | "on" | "off" | "null" | "y" | "n"
        )
        || text.bytes().all(|b| b.is_ascii_digit())
    {
        return serde_json::to_string(text).ok();
    }
    // Leave other numeric forms to the YAML writer.
    if text.as_bytes()[0].is_ascii_digit()
        && (text.parse::<f64>().is_ok()
            || ["0x", "0o", "0X", "0O"].iter().any(|p| text.starts_with(p)))
    {
        return None;
    }
    Some(text.to_owned())
}

impl<'a> Branch<'a> {
    pub fn new(slug: &'a str, hosts: &Hosts) -> Option<Self> {
        if slug.len() > 63
            || hosts.dev.len() > 253
            || hosts.alias.as_ref().is_some_and(|s| s.len() > 253)
        {
            return None;
        }
        let dev = hosts.dev.to_ascii_lowercase();
        let mut bases = vec![dev.clone()];
        if let Some(alias) = &hosts.alias {
            bases.push(alias.to_ascii_lowercase());
        }
        // resolveProjectRouteBaseHosts includes both managed spellings and
        // the default OAuth alias even when OAuth is disabled.
        if let Some(stem) = managed_stem(&dev) {
            bases.extend([
                format!("{stem}.hack"),
                format!("{stem}.hack.local"),
                format!("{stem}.hack.gy"),
            ]);
        }
        Some(Self {
            slug,
            bases,
            text: String::new(),
        })
    }

    pub fn value(&self) -> Option<String> {
        scalar(self.slug)
    }

    pub fn host(&self, host: &str) -> Option<String> {
        let host = host.to_ascii_lowercase();
        for base in &self.bases {
            if host == *base {
                return Some(format!("{}.{base}", self.slug));
            }
            if let Some(prefix) = host.strip_suffix(base).and_then(|s| s.strip_suffix('.')) {
                if prefix
                    .rsplit_once('.')
                    .is_some_and(|(_, end)| end == self.slug)
                {
                    return Some(host);
                }
                return Some(format!("{prefix}.{}.{base}", self.slug));
            }
        }
        None
    }

    fn site(&self, raw: &str) -> Option<String> {
        let (scheme, rest) = match raw.split_once("://") {
            Some((s, tail)) if ["http", "https"].iter().any(|v| s.eq_ignore_ascii_case(v)) => {
                (&raw[..s.len() + 3], tail)
            }
            Some(_) => return None,
            None => ("", raw),
        };
        if rest.contains('/') {
            return None;
        }
        let (host, port) = match rest.split_once(':') {
            None => (rest, ""),
            Some((name, digits))
                if (1..=5).contains(&digits.len())
                    && digits.bytes().all(|b| b.is_ascii_digit()) =>
            {
                (name, &rest[name.len()..])
            }
            Some(_) => return None,
        };
        Some(format!("{scheme}{}{port}", self.host(host)?))
    }

    fn rewrite(&self, value: &str) -> Option<Option<String>> {
        let mut out = IndexSet::new();
        let mut changed = false;
        let mut remaining = MAX_INPUT_BYTES;
        for site in value
            .split(|c: char| c == ',' || c.is_ascii_whitespace())
            .filter(|s| !s.is_empty())
        {
            let Some(next) = self.site(site) else {
                changed = true;
                continue;
            };
            changed |= next != site;
            remaining = remaining.checked_sub(next.len() + 2)?;
            out.insert(next);
        }
        if !changed {
            return Some(None);
        }
        if out.is_empty() {
            return None;
        }
        Some(Some(out.into_iter().collect::<Vec<_>>().join(", ")))
    }

    /// Returns the effective primary caddy value when an override is
    /// needed. Numbered site labels affect routing, but runtime metadata
    /// reads the unnumbered label alone.
    pub fn labels(&mut self, service: &str, labels: &[(&str, &str)]) -> Option<Option<String>> {
        let mut next = IndexMap::new();
        let mut changed = false;
        for &(key, value) in labels {
            let replacement = if site_label(key) {
                if !value.is_ascii() || value.contains(['$', '{', '}']) {
                    return None;
                }
                self.rewrite(value)?
            } else {
                None
            };
            changed |= replacement.is_some();
            if next
                .insert(key, replacement.unwrap_or_else(|| value.to_owned()))
                .is_some()
            {
                return None;
            }
        }
        if !changed {
            return Some(None);
        }
        if self.text.is_empty() {
            self.text.push_str("services:\n");
        }
        writeln!(self.text, "  {service}:\n    labels:").ok()?;
        for (key, value) in &next {
            if !plain(key)
                || !(site_label(key) || key.starts_with("caddy.") || key.starts_with("caddy_"))
            {
                return None;
            }
            writeln!(self.text, "      {key}: {}", scalar(value)?).ok()?;
            if self.text.len() > MAX_INPUT_BYTES {
                return None;
            }
        }
        Some(next.get("caddy").cloned())
    }

    pub fn finish(self) -> Option<String> {
        (!self.text.is_empty()).then_some(self.text)
    }
}
