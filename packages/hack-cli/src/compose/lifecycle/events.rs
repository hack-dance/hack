//! Timeouts are advisory. A partial event stream must never fail or
//! repeat a completed operation, nor fold a different run into it.
use super::*;
use std::collections::{HashMap, HashSet};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

fn timestamp(row: &Value) -> Option<f64> {
    row["timeNano"]
        .as_f64()
        .or_else(|| row["time"].as_f64().map(|sec| sec * 1e9))
        .filter(|v| v.is_finite())
}

fn grouped(
    events: &str,
    ids: &[String],
    service: Option<&str>,
    since: f64,
    until: f64,
) -> std::collections::BTreeMap<String, u64> {
    let selected: HashSet<_> = ids.iter().map(String::as_str).collect();
    let mut signals = HashMap::new();
    let mut longest = std::collections::BTreeMap::<String, u64>::new();
    for line in events.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let actor = &row["Actor"];
        let Some(id) = actor["ID"]
            .as_str()
            .filter(|v| !v.is_empty())
            .or_else(|| row["id"].as_str())
        else {
            continue;
        };
        if id.is_empty() || (service.is_some() && !selected.contains(id)) {
            continue;
        }
        let action = row["Action"].as_str().or_else(|| row["status"].as_str());
        if matches!(action, Some("start" | "restart" | "die" | "stop")) {
            signals.remove(id);
            continue;
        }
        let labels = &actor["Attributes"];
        let Some(name) = labels["com.docker.compose.service"]
            .as_str()
            .map(settings::trim)
            .filter(|s| crate::compose::service_name(s))
        else {
            continue;
        };
        if action != Some("kill") || service.is_some_and(|s| s != name) {
            continue;
        }
        let Some(at) = timestamp(&row) else {
            continue;
        };
        let signal = &labels["signal"];
        let Some(signal) = signal
            .as_str()
            .map(settings::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_ascii_uppercase)
            .or_else(|| signal.as_f64().map(|n| n.trunc().to_string()))
        else {
            continue;
        };
        if !matches!(signal.as_str(), "9" | "KILL" | "SIGKILL") {
            signals.insert(id.to_owned(), at);
        } else if let Some(before) = signals.remove(id)
            && before >= since
            && at >= before
            && at <= until
        {
            let entry = longest.entry(name.to_owned()).or_default();
            *entry = (*entry).max(((at - before) / 1e6).round() as u64);
        }
    }
    longest
}

pub(super) fn observe(scope: &Scope, ids: &[String], since: &str, until: &str) -> Option<u64> {
    collect(scope, ids, since, until)?
        .get(scope.requested.first().copied()?)
        .copied()
}
pub(super) fn collect(
    scope: &Scope,
    ids: &[String],
    since: &str,
    until: &str,
) -> Option<std::collections::BTreeMap<String, u64>> {
    let mut cmd = scope
        .docker(
            &[
                "events",
                "--since",
                since,
                "--until",
                until,
                "--filter",
                "type=container",
                "--filter",
                &format!("label=com.docker.compose.project={}", scope.project),
                "--format",
                "{{json .}}",
            ],
            &[],
        )
        .ok()?;
    query(
        &mut cmd,
        scope.signal,
        ids,
        scope.requested.first().copied(),
        since,
        until,
    )
}

pub(in crate::compose) fn query(
    cmd: &mut std::process::Command,
    signal: &AtomicUsize,
    ids: &[String],
    service: Option<&str>,
    since: &str,
    until: &str,
) -> Option<std::collections::BTreeMap<String, u64>> {
    let response = Task::capture(cmd, &[], signal, Duration::from_secs(2)).ok()?;
    if !response.status.success() {
        return None;
    }
    let nanos = |text| {
        OffsetDateTime::parse(text, &Rfc3339)
            .ok()
            .map(|t| t.unix_timestamp_nanos() as f64)
    };
    Some(grouped(
        std::str::from_utf8(&response.stdout).ok()?,
        ids,
        service,
        nanos(since)?,
        nanos(until)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timeouts_need_a_graceful_signal_and_kill_in_the_same_selected_execution() {
        let event = |id: &str, action: &str, signal: Value, t: u64| {
            json!({"Actor":{"ID":id,"Attributes":{"signal":signal,"com.docker.compose.service":"db"}},"Action":action,"timeNano":t*1_000_000}).to_string()
        };
        let check = |rows: Vec<String>| {
            grouped(
                &rows.join("\n"),
                &["aa".into(), "bb".into()],
                Some("db"),
                5e6,
                400e6,
            )
            .get("db")
            .copied()
        };
        let first = event("aa", "kill", json!(15), 10);
        let kill = event("aa", "kill", json!("sigkill"), 80);
        assert_eq!(
            check(vec![
                first.clone(),
                event("aa", "restart", Value::Null, 20),
                kill.clone()
            ]),
            None
        );
        assert_eq!(
            check(vec![first.clone(), event("aa", "kill", json!(9), 401)]),
            None
        );
        assert_eq!(
            check(vec![
                first,
                event("bb", "kill", json!("SIGINT"), 30),
                kill,
                event("bb", "kill", json!(9), 200),
                event("cc", "kill", json!(15), 9),
                event("cc", "kill", json!(9), 391)
            ]),
            Some(170)
        );
    }
}
