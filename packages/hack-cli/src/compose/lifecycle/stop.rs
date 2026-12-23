//! Stop by exact IDs. Neither a Compose service glob nor an unconfirmed
//! replica belongs in the success receipt for a partial stop.
use super::*;
use std::collections::{HashMap, HashSet};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const INSPECT: &str = r#"{"Id":{{json .Id}},"State":{"Status":{{json .State.Status}},"StartedAt":{{json .State.StartedAt}}}}"#;

pub(crate) fn parse_stop_timeout(raw: &str) -> Result<u64, String> {
    if let Ok(n) = raw.parse::<u64>()
        && n <= 600
        && n.to_string() == raw
    {
        return Ok(n);
    }
    Err(format!(
        "Invalid --timeout value ({}): must be an integer from 0 to 600 seconds.",
        Value::String(raw.into())
    ))
}

pub(super) fn timeout(scope: &Scope) -> Result<Option<u64>, Error> {
    if let Some(raw) = scope.cmd.value("timeout") {
        return parse_stop_timeout(raw).map(Some).map_err(Error::Usage);
    }
    match scope.selection.compose.settings.get("compose").and_then(|c|c.get("downTimeoutSeconds")){
    None=>Ok(None),
    Some(v)=>v.as_u64().filter(|n|*n<=600).map(Some).ok_or(Error::Closed("E_CONFIG_INVALID","Invalid compose.downTimeoutSeconds in .hack/hack.config.json: must be an integer from 0 to 600 seconds."))
 }
}

fn active_ids(scope: &Scope) -> Result<Vec<String>, Error> {
    let service = scope.requested.first().copied().ok_or_else(conflict)?;
    let mut docker = scope.docker(
        &[
            "ps",
            "--all",
            "--no-trunc",
            "--filter",
            &format!("label=com.docker.compose.project={}", scope.project),
            "--format",
            &PROTOCOL.container_list,
        ],
        &[],
    )?;
    let raw = ownership::listing(&mut docker, scope.signal, false)?;
    ownership::require(&raw, &scope.selection.project.dir, &[service], "stop")?;
    let mut active = vec![];
    let mut known = scope
        .selection
        .compose
        .services
        .iter()
        .any(|s| s == service);
    let mut ids = HashSet::new();
    for row in ownership::rows(&raw)? {
        if row["Service"] != service
            || ownership::label(&row["Labels"], "com.docker.compose.oneoff")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        {
            continue;
        }
        known = true;
        let id = row["ID"].as_str().ok_or_else(conflict)?;
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            || !ids.insert(id.to_owned())
        {
            return Err(Error::compose(
                "docker compose ps printed an unexpected entry",
            ));
        }
        if !matches!(row["State"].as_str(), Some("created" | "exited" | "dead")) {
            active.push(id.to_owned());
        }
    }
    if !known {
        return Err(Error::Usage(format!("Unknown service {service}.")));
    }
    Ok(active)
}

fn executions(scope: &Scope, ids: &[String]) -> Option<HashMap<String, String>> {
    let mut cmd = scope
        .docker(
            &["inspect", "--type", "container", "--format", INSPECT, "--"],
            ids,
        )
        .ok()?;
    let result = Task::capture_bounded(
        &mut cmd,
        &[],
        scope.signal,
        Duration::from_secs(15),
        ids.len().checked_mul(256)?,
        4096,
    )
    .ok()?;
    let mut found = HashMap::new();
    for line in std::str::from_utf8(&result.stdout).ok()?.lines() {
        if let Ok(row) = serde_json::from_str::<Value>(line)
            && let Some(id) = row["Id"].as_str()
            && row["State"]["Status"].is_string()
            && let Some(at) = row["State"]["StartedAt"].as_str()
            && !at.starts_with("0001-")
            && OffsetDateTime::parse(at, &Rfc3339).is_ok()
        {
            found.insert(id.to_owned(), at.to_owned());
        }
    }
    Some(found)
}

fn receipt(ids: &[String], starts: &HashMap<String, String>) -> Value {
    let executions = ids
        .iter()
        .filter_map(|id| starts.get(id).map(|at| json!({"id":id,"startedAt":at})))
        .collect::<Vec<_>>();
    json!({"stoppedContainerIds":ids,"stoppedContainers":executions,"stoppedAt":output::now()})
}

pub(super) fn run(scope: &Scope) -> Result<io::Result<ExitCode>, Error> {
    let budget = timeout(scope)?;
    let ids = active_ids(scope)?;
    let json = scope.cmd.flag("json");
    let mut starts = HashMap::new();
    let mut wait = None;
    let service = scope.requested.first().copied().ok_or_else(conflict)?;
    let mut stopped = vec![];
    if !ids.is_empty() {
        if json {
            starts = executions(scope, &ids).unwrap_or_default();
        }
        let mut command = match budget {
            Some(n) => scope.docker(&["stop", "--timeout", &n.to_string(), "--"], &ids)?,
            None => scope.docker(&["stop", "--"], &ids)?,
        };
        let mut mutation = scope.begin()?;
        let since = output::now();
        let result = scope.dispatch(&mut mutation, &mut command, Duration::from_secs(600))?;
        let until = output::now().max(since.clone());
        if !result.status.success() {
            let code = result.status.code().unwrap_or(1);
            let message = format!("Could not stop {service} (Docker exit {code}).");
            if !json {
                return Err(Error::Compose(message));
            }
            let raw = String::from_utf8_lossy(&result.stdout);
            let confirmed = raw.lines().map(settings::trim).collect::<HashSet<_>>();
            let subset = ids
                .into_iter()
                .filter(|id| confirmed.contains(&**id))
                .collect::<Vec<_>>();
            let detail = (!subset.is_empty()).then(|| receipt(&subset, &starts));
            return Ok(stream::failure(
                "E_COMPOSE_FAILED",
                &message,
                detail,
                scope.signal,
            ));
        }
        wait = events::observe(scope, &ids, &since, &until);
        stopped.push(service);
    } else {
        scope.initial().ok_or_else(conflict)?;
    }
    if let Some(code) = interrupted_exit(scope.signal) {
        return Ok(Ok(code));
    }
    if !json {
        let mut lines = format!("{service} stopped");
        if let Some(ms) = wait {
            let duration = output::duration(ms as f64 / 1000.0);
            lines.push_str(&format!("\n! kill timeout  {service} ({duration}) did not exit on its stop signal\nHandle SIGTERM / stop_signal (or use init: true / exec form) or set a shorter stop_grace_period / shutdown.grace."));
        }
        return Ok(stream::line(io::stdout(), &lines, scope.signal));
    }
    let mut data = scope.data(json!({"started":[],"completed":[],"stopped":stopped,"failed":[]}));
    if let Some(ms) = wait {
        data["killTimeouts"] = json!([{"service":service,"waitMs":ms}]);
    }
    if let Value::Object(values) = receipt(&ids, &starts) {
        data.as_object_mut().ok_or_else(conflict)?.extend(values);
    }
    Ok(stream::result(data, scope.signal))
}
