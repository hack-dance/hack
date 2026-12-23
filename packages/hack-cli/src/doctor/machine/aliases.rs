//! The read-only alias scan is independent of the current project.
//! Validate names before counting. No untrusted name reaches the report.
use super::*;
use std::{collections::HashSet, time::Duration};

fn names(value: &Value) -> Option<Vec<&str>> {
    let entries = value.as_array()?;
    if entries.len() > 128 {
        return None;
    }
    entries
        .iter()
        .map(|name| {
            let s = name.as_str()?.strip_prefix("hkl-")?;
            (s.len() == 12
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
            .then_some(s)
        })
        .collect()
}

fn summary(data: &Value) -> Option<(&'static str, String)> {
    let removed: HashSet<_> = names(&data["removed"])?.into_iter().collect();
    let retained = |key: &str| -> Option<usize> {
        Some(
            names(&data[key])?
                .into_iter()
                .filter(|s| !removed.contains(s))
                .count(),
        )
    };
    let uncertain = retained("uncertain_volume")?;
    let total = uncertain + retained("dangling")?;
    let incomplete = data["incomplete"].as_bool()?;
    let subject = |n| format!("{n} temporary {}", if n == 1 { "alias" } else { "aliases" });
    let mut detail = if total > 0 {
        format!(
            "{} {}",
            subject(total),
            if total == uncertain {
                "cannot be attributed"
            } else {
                "to inspect"
            }
        )
    } else if !removed.is_empty() {
        format!("{} removed", subject(removed.len()))
    } else if incomplete {
        "Temporary alias scan incomplete".into()
    } else {
        "No old dangling provider HOME aliases found".into()
    };
    if incomplete && (total > 0 || !removed.is_empty()) {
        detail.push_str(" (scan incomplete)");
    }
    Some((if incomplete { "warn" } else { "ok" }, detail))
}

pub(super) fn observe(audit: &mut Audit, runtime: &Runtime<'_>) {
    let start = Instant::now();
    let (level, detail) = match runtime.read(
        &["runtime", "temp-aliases", "--json"],
        None,
        Duration::from_secs(3),
    ) {
        None => ("warn", "Temporary alias scan unavailable".into()),
        Some(data) => {
            summary(&data).unwrap_or_else(|| ("warn", "Temporary alias scan incomplete".into()))
        }
    };
    audit.record(
        "native temporary aliases",
        start,
        level,
        format!("{detail} · hack native temp-aliases"),
    )["scope"] = json!("machine");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_valid_remaining_aliases_are_counted() {
        let mut data = json!({"uncertain_volume":["hkl-0123456789ab"],"dangling":["hkl-111111111111"],"removed":["hkl-111111111111"],"incomplete":true});
        assert_eq!(
            summary(&data),
            Some((
                "warn",
                "1 temporary alias cannot be attributed (scan incomplete)".into()
            ))
        );
        data["removed"] = json!([]);
        data["incomplete"] = json!(false);
        assert_eq!(
            summary(&data),
            Some(("ok", "2 temporary aliases to inspect".into()))
        );
        data["dangling"] = json!(["hkl-0123456789AF"]);
        assert!(summary(&data).is_none());
        data["dangling"] = json!(vec!["hkl-111111111111"; 129]);
        assert!(summary(&data).is_none());
    }
}
