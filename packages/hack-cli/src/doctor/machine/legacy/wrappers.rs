//! Predict refusals only on services that need the managed env launcher
//! or host dependency wrapper. Profile-only findings remain informational.
use super::*;

fn compiled_user(user: &Value) -> bool {
    const MAX: u64 = i32::MAX as u64;
    if user.is_null() {
        return true;
    }
    let Some(value) = user.as_str() else {
        return user
            .as_f64()
            .is_some_and(|n| n.fract() == 0.0 && (0.0..=MAX as f64).contains(&n));
    };
    if value.is_empty() || value.contains('$') {
        return true;
    }
    let fields = value.split(':').collect::<Vec<_>>();
    if fields.len() > 2 {
        return false;
    }
    let numeric = |s: &str| !s.is_empty() && s.len() <= 10 && s.bytes().all(|c| c.is_ascii_digit());
    if fields.iter().all(|field| numeric(field)) {
        return fields
            .iter()
            .all(|s| s.parse::<u64>().is_ok_and(|n| n <= MAX));
    }
    fields.iter().all(|field| {
        numeric(field)
            || ((1..=32).contains(&field.len())
                && field.bytes().enumerate().all(|(i, c)| {
                    c.is_ascii_alphabetic()
                        || c == b'_'
                        || (i > 0 && (c.is_ascii_digit() || b".-".contains(&c)))
                }))
    })
}

fn empty(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
        || value.as_str().is_some_and(|s| settings::trim(s).is_empty())
}
fn executable(service: &Value) -> bool {
    let mut selected = &service["entrypoint"];
    if empty(selected) {
        selected = &service["command"];
        if selected.is_null() || empty(selected) {
            return false;
        }
    }
    !matches!(selected[0].as_str(), Some("" | "/"))
}

fn health(check: &Value) -> bool {
    let test = &check["test"];
    if check["disable"] == true || check.get("x-hack-http").is_some() || test.is_null() {
        return true;
    }
    if let Some(text) = test.as_str() {
        return !settings::trim(text).is_empty();
    }
    let Some((kind, rest)) = test.as_array().and_then(|v| v.split_first()) else {
        return false;
    };
    let first = rest
        .first()
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    match kind.as_str() {
        Some("NONE") => true,
        Some("CMD") => first && rest.iter().all(Value::is_string),
        Some("CMD-SHELL") => first && rest.len() == 1,
        _ => false,
    }
}
fn reserved(item: &Value, dependency: bool) -> bool {
    let name = if let Some(spec) = item.as_str() {
        spec.split(':').nth(1).unwrap_or(spec)
    } else {
        item["target"].as_str().unwrap_or_default()
    };
    let path = if name.len() > 1 {
        name.strip_suffix('/').unwrap_or(name)
    } else {
        name
    };
    matches!(path, "/" | "/run")
        || path.starts_with("/run/hack-environment")
        || (dependency
            && [
                "/run/hack-relay-guest",
                "/run/hack-startup",
                "/run/hack-dependencies",
            ]
            .iter()
            .any(|prefix| {
                path == *prefix
                    || path
                        .strip_prefix(prefix)
                        .is_some_and(|s| s.starts_with('/'))
            }))
}

fn gateway(hosts: &Value) -> bool {
    hosts
        .as_object()
        .is_some_and(|m| m.values().any(|v| v == "host-gateway"))
        || hosts.as_array().is_some_and(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .any(|v| v.ends_with("host-gateway"))
        })
}
fn managed(env: &Value) -> bool {
    env.as_object()
        .is_some_and(|m| m.values().any(Value::is_null))
        || env.as_array().is_some_and(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .any(|v| !v.contains('='))
        })
}

pub(super) fn observe(audit: &mut Audit, doc: &Value, aliases: bool) {
    let start = Instant::now();
    let mut messages = [vec![], vec![]];
    let mut items = [vec![], vec![]];
    let services = doc["services"].as_object().expect("validated services");
    let mut names = services.keys().collect::<Vec<_>>();
    names.sort_unstable();
    for name in names {
        let s = &services[name];
        let dependencies = aliases || gateway(&s["extra_hosts"]);
        if !dependencies && !managed(&s["environment"]) {
            continue;
        }
        let behind = usize::from(
            !s["profiles"].is_null() && !s["profiles"].as_array().is_some_and(Vec::is_empty),
        );
        let mut add = |field: &str, what: &str, advice: &str| {
            if items[0].len() + items[1].len() < 32 {
                items[behind].push(json!({"service":name,"field":field}));
                messages[behind].push(format!("service {name} {what} ({advice})"));
            }
        };
        if !executable(s) {
            add(
                "entrypoint",
                "entrypoint or command",
                "the process must name an executable",
            );
        }
        if !health(&s["healthcheck"]) {
            add(
                "healthcheck",
                "healthcheck test",
                "use an exec-form CMD test that names an executable",
            );
        }
        if !compiled_user(&s["user"]) {
            add("user", "user", "use a numeric UID or UID:GID");
        }
        if s["stop_signal"]
            .as_str()
            .is_some_and(|sig| !matches!(sig, "SIGTERM" | "SIGINT" | "SIGQUIT" | "SIGKILL"))
        {
            add(
                "stop_signal",
                "stop_signal",
                "use SIGTERM, SIGINT, SIGQUIT or SIGKILL",
            );
        }
        if s["volumes"]
            .as_array()
            .is_some_and(|v| v.iter().any(|mount| reserved(mount, dependencies)))
        {
            add(
                "mounts",
                "volume target",
                "a volume target overlaps a path the wrapper reserves",
            );
        }
    }
    let (status, mut msg) = if messages[0].is_empty() {
        ("ok","No Compose setting blocks native process wrapping for the services that always run; native up checks image entrypoints, commands and users before it reserves anything and names every refused service at once.".into())
    } else {
        (
            "warn",
            format!(
                "Native up would refuse to wrap these services' processes: {}.",
                messages[0].join("; ")
            ),
        )
    };
    let mut report = json!({"refusals":items[0]});
    if !messages[1].is_empty() {
        msg.push_str(&format!(
            " Only when their profile is selected: {}.",
            messages[1].join("; ")
        ));
        report["profiled"] = json!(items[1]);
    }
    audit.record("native process wrappers", start, status, msg)["nativeProcess"] = report;
}
