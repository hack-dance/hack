use super::*;

pub(super) fn one_shot(v: &Value) -> bool {
    v == &json!({"hack.service.one-shot":"true"}) || v == &json!(["hack.service.one-shot=true"])
}
fn duration(v: &Value) -> bool {
    let Some(s) = v.as_str() else {
        return false;
    };
    for (unit, mult) in [("ms", 1), ("s", 1000), ("m", 60_000), ("h", 3_600_000)] {
        if let Some(n) = s.strip_suffix(unit) {
            return n.bytes().all(|b| b.is_ascii_digit())
                && n.parse::<u32>()
                    .ok()
                    .and_then(|v| v.checked_mul(mult))
                    .is_some_and(|v| v > 0);
        }
    }
    false
}
fn health(v: &Value) -> Option<Value> {
    if v.as_object()?.keys().any(|s| {
        !matches!(
            s.as_str(),
            "test" | "timeout" | "interval" | "retries" | "disable"
        )
    }) || v.get("disable").is_some_and(|b| b != false)
        || !duration(&v["interval"])
        || !duration(&v["timeout"])
    {
        return None;
    }
    let retries = v["retries"].as_f64()?;
    if retries.fract() != 0. || retries < 1. || retries > u32::MAX as f64 {
        return None;
    }
    let check = v["test"].as_array()?;
    if check.len() < 2 || check[0] != "CMD" {
        return None;
    }
    let exec = check[1..]
        .iter()
        .map(|v| workload::literal(v.as_str()?))
        .collect::<Option<Vec<_>>>()?;
    if exec[0].is_empty() {
        return None;
    }
    Some(
        json!({"kind":"exec","command":{"exec":exec},"interval":v["interval"],"timeout":v["timeout"],"retries":retries as u32}),
    )
}
fn edges(value: &Value) -> Option<Vec<(&str, &'static str)>> {
    if let Some(values) = value.as_array() {
        let mut seen = BTreeSet::new();
        return values
            .iter()
            .map(|v| {
                let s = v.as_str()?;
                (name(s) && seen.insert(s)).then_some((s, "started"))
            })
            .collect();
    }
    value
        .as_object()?
        .iter()
        .map(|(service, edge)| {
            if !name(service)
                || edge
                    .as_object()?
                    .keys()
                    .any(|k| !matches!(k.as_str(), "condition" | "required" | "restart"))
                || edge.get("required").is_some_and(|v| v != true)
                || edge.get("restart").is_some_and(|v| v != false)
            {
                return None;
            }
            let condition = match edge.get("condition") {
                None => "started",
                Some(s) => match s.as_str()? {
                    "service_started" => "started",
                    "service_healthy" => "ready",
                    "service_completed_successfully" => "completed",
                    _ => return None,
                },
            };
            Some((service.as_str(), condition))
        })
        .collect()
}
pub(super) fn jobs(services: &serde_json::Map<String, Value>) -> BTreeSet<&str> {
    let mut jobs = BTreeSet::new();
    for (key, src) in services {
        if one_shot(&src["labels"]) {
            jobs.insert(key.as_str());
        }
        for (target, condition) in edges(&src["depends_on"]).unwrap_or_default() {
            if condition == "completed" {
                jobs.insert(target);
            }
        }
    }
    jobs
}
pub(super) fn map(
    w: &mut workload::Workload<'_>,
    jobs: &BTreeSet<&str>,
    services: &serde_json::Map<String, Value>,
) {
    const INVALID: &str = "dependency_or_health_contract_unsupported";
    if let Some(value) = w.input.get("depends_on") {
        if let Some(entries) = edges(value) {
            if entries
                .iter()
                .any(|(s, c)| *c != "completed" && jobs.contains(s))
            {
                w.refuse("depends_on", "mixed_job_service_dependency");
            } else {
                let deps = entries
                    .iter()
                    .map(|(s, c)| {
                        if *c == "completed" {
                            json!({"job":s,"condition":c})
                        } else {
                            json!({"service":s,"condition":c})
                        }
                    })
                    .collect();
                w.store(
                    "depends_on",
                    "depends_on",
                    Value::Array(deps),
                    "compose_readiness_contract",
                );
            }
            for (target, condition) in entries {
                if condition == "completed" && !services.contains_key(target) {
                    w.fields.refuse(
                        COMPOSE,
                        &pointer(&pointer(&w.src, "depends_on"), target),
                        "undeclared_job_target",
                    );
                }
            }
        } else {
            w.refuse("depends_on", INVALID);
        }
    }
    if let Some(v) = w.input.get("healthcheck") {
        if w.job {
            w.refuse("healthcheck", "job_healthcheck_unsupported");
        } else if let Some(h) = health(v) {
            w.store("healthcheck", "readiness", h, "compose_readiness_contract");
        } else {
            w.refuse("healthcheck", INVALID);
        }
    }
}
