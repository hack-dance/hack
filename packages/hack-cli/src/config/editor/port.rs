//! Validate the portions of a Compose port that are known before variable
//! expansion. Interpolations can supply separators, ranges or a whole host.
use super::*;

/// Replace whole Compose variable references with wildcards, without
/// resolving variables or exposing their default values.
fn template(raw: &str) -> Option<String> {
    if raw.contains('*') {
        return None;
    }
    let mut out = String::new();
    let mut depth = 0;
    let mut input = raw.chars().peekable();
    while let Some(c) = input.next() {
        if c != '$' {
            if depth == 0 {
                out.push(c);
            } else if c == '}' {
                depth -= 1;
            }
            continue;
        }
        if input.next_if_eq(&'$').is_some() {
            if depth == 0 {
                out.push('$');
            }
            continue;
        }
        let braced = input.next_if_eq(&'{').is_some();
        input.next_if(|c| c.is_ascii_alphabetic() || *c == '_')?;
        while input
            .next_if(|c| c.is_ascii_alphanumeric() || *c == '_')
            .is_some()
        {}
        if depth == 0 && !out.ends_with('*') {
            out.push('*');
        }
        if braced && input.next_if_eq(&'}').is_none() {
            input.next_if_eq(&':');
            input.next_if(|c| matches!(*c, '-' | '+' | '?'))?;
            depth += 1;
        }
    }
    (depth == 0).then_some(out)
}

fn matches(pattern: &str, options: &[&str]) -> bool {
    options.iter().any(|&s| {
        let mut possible = vec![false; s.len() + 1];
        possible[0] = true;
        for ch in pattern.bytes() {
            if ch == b'*' {
                for i in 1..possible.len() {
                    possible[i] |= possible[i - 1];
                }
            } else {
                for i in (1..possible.len()).rev() {
                    possible[i] = possible[i - 1] && s.as_bytes()[i - 1] == ch;
                }
                possible[0] = false;
            }
        }
        possible[s.len()]
    })
}

pub(super) fn condition(value: &str) -> bool {
    template(value).is_some_and(|t| {
        matches(
            &t,
            &[
                "service_started",
                "service_healthy",
                "service_completed_successfully",
            ],
        )
    })
}

fn number(raw: &str, zero: bool) -> Option<u16> {
    if raw.is_empty() {
        return None;
    }
    let mut value = 0_u16;
    for b in raw.bytes().filter(|b| *b != b'*') {
        if !b.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u16::from(b - b'0'))?;
    }
    (value > 0 || raw.contains('*') || zero && raw == "0").then_some(value)
}
fn range(value: &str, zero: bool) -> Option<u16> {
    if let Some((left, right)) = value.split_once('-') {
        let a = number(left, false)?;
        let b = number(right, false)?;
        if value.contains('*') {
            return Some(0);
        }
        b.checked_sub(a)
    } else {
        number(value, zero).map(|_| 0)
    }
}
fn pair(published: &str, target: &str) -> bool {
    let Some(span) = range(target, false) else {
        return false;
    };
    published.is_empty()
        || range(published, true).is_some_and(|size| {
            span == 0 || span == size || published.contains('*') || target.contains('*')
        })
}
fn ipv4(host: &str) -> bool {
    let fits = |digits: &str, prefix: bool| {
        digits.len() < 2
            || digits.len() <= 3
                && if digits.starts_with('0') {
                    prefix && digits.len() == 2
                } else {
                    digits.parse::<u8>().is_ok()
                }
    };
    let mut count = 0;
    for part in host.split('.') {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit() || b == b'*') {
            return false;
        }
        count += 1;
        let mut digits = String::new();
        let mut prefix = part.starts_with('*');
        for run in part.split('*') {
            if run.len() > 3 {
                return false;
            }
            let next = format!("{digits}{run}");
            if fits(&next, prefix) {
                digits = next;
            } else {
                if !fits(&digits, prefix) {
                    return false;
                }
                digits = run.to_owned();
                count += 1;
                prefix = true;
            }
        }
        if !fits(&digits, prefix) || count > 4 {
            return false;
        }
    }
    true
}

fn host(value: &str) -> bool {
    let inner = value.strip_prefix('[').and_then(|s| s.strip_suffix(']'));
    let addr = inner.unwrap_or(value);
    if !addr.contains('*') {
        return addr.parse::<std::net::IpAddr>().is_ok();
    }
    if inner.is_none() && !addr.contains(':') && addr.contains('.') {
        return ipv4(addr);
    }
    if !addr
        .bytes()
        .all(|b| b.is_ascii_hexdigit() || b":.*".contains(&b))
        || addr.matches("::").count() > 1
        || addr.starts_with(':') && !addr.starts_with("::")
        || addr.ends_with(':') && !addr.ends_with("::")
    {
        return false;
    }
    let mut groups = usize::from(addr.contains("::"));
    let mut parts = addr
        .split("::")
        .filter(|s| !s.is_empty())
        .flat_map(|s| s.split(':'))
        .peekable();
    while let Some(part) = parts.next() {
        if part.is_empty() {
            return false;
        }
        if part.contains('.') {
            if parts.peek().is_some() || !ipv4(part) {
                return false;
            }
            groups += 2;
        } else {
            groups += 1;
            let mut width = 0;
            for run in part.split('*') {
                if run.len() > 4 {
                    return false;
                }
                if width + run.len() > 4 {
                    groups += 1;
                    width = 0;
                }
                width += run.len();
            }
        }
    }
    groups <= 8
}

fn optional(s: &str) -> bool {
    matches!(s, "" | "[]") || host(s)
}

fn variable_pair(s: &str) -> bool {
    if !s.contains('*') {
        return false;
    }
    // The same variable may supply both the colon and digits on either side.
    let candidates = |reverse: bool| {
        let mut indexes = BTreeSet::new();
        let (mut minimum, mut place) = (0_u64, 1_u64);
        let (mut variable, mut hyphen) = (false, false);
        for n in 0..s.len() {
            let i = if reverse { s.len() - 1 - n } else { n };
            match s.as_bytes()[i] {
                b'*' => {
                    variable = true;
                    indexes.insert(i);
                }
                b'-' if !hyphen && (variable || minimum > 0) => {
                    hyphen = true;
                    variable = false;
                    minimum = 0;
                    place = 1;
                }
                b @ b'0'..=b'9' => {
                    let digit = u64::from(b - b'0');
                    minimum = if reverse {
                        minimum + digit * place
                    } else {
                        minimum * 10 + digit
                    };
                    if minimum > 65535 {
                        break;
                    }
                    place = (place * 10).min(65536);
                }
                _ => break,
            }
        }
        indexes
    };
    !candidates(false).is_disjoint(&candidates(true))
}
fn valid(raw: &str) -> bool {
    let Some(t) = template(raw) else {
        return false;
    };
    let (mapping, protocol) = t.split_once('/').unwrap_or((&t, "tcp"));
    if !matches(protocol, &["tcp", "udp", "sctp"]) {
        return false;
    }
    let mut parts = mapping.rsplitn(3, ':');
    let target = parts.next().unwrap_or_default();
    let published = parts.next().unwrap_or_default();
    if optional(parts.next().unwrap_or_default()) && pair(published, target) {
        return true;
    }
    let prefix = mapping.rsplit_once(':').map_or("", |(prefix, _)| prefix);
    if optional(prefix) && variable_pair(target) {
        return true;
    }
    for (i, _) in mapping.match_indices('*') {
        let (head, tail) = mapping.split_at(i);
        if head.len() > 95 {
            break;
        }
        if (optional(head)
            || host(&format!("{head}*"))
            || head.starts_with('[') && host(&format!("{head}*]")))
            && tail
                .split_once(':')
                .map_or_else(|| variable_pair(tail), |(a, b)| pair(a, b))
        {
            return true;
        }
    }
    false
}
pub(super) fn short(port: &Value) -> bool {
    port.as_str().is_some_and(valid) || port.as_u64().is_some_and(|n| (1..=65535).contains(&n))
}
pub(super) fn source(port: &Yaml) -> bool {
    if !port.is_mapping() {
        return port.as_str().is_some_and(valid)
            || port.as_u64().is_some_and(|n| (1..=65535).contains(&n));
    }
    port.get("target").is_some_and(|v| {
        v.as_u64().is_some_and(|n| (1..=65535).contains(&n))
            || v.as_str()
                .and_then(template)
                .and_then(|s| number(&s, false))
                .is_some()
    }) && port.get("published").is_none_or(|v| {
        v.as_u64().is_some_and(|n| n <= 65535)
            || v.as_str()
                .and_then(template)
                .and_then(|s| range(&s, true))
                .is_some()
    }) && port
        .get("host_ip")
        .is_none_or(|v| v.as_str().and_then(template).is_some_and(|s| host(&s)))
}
