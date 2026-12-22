use super::{super::timestamp, Source};
use crate::{
    compose::{self, mux},
    host::processes::Snapshot,
};
use serde_json::{Value, json};
use std::{path::Path, sync::atomic::AtomicUsize};

fn inspect(source: &Source, entry: &Value, signal: &AtomicUsize) -> Option<&'static str> {
    let name = entry["sessionName"].as_str()?.trim();
    let Some(session) = mux::lookup(name, signal)? else {
        return Some("absent");
    };
    let processes = entry["processes"].as_array()?;
    let result = if let Some(token) = entry["ownershipToken"].as_str().filter(|t| !t.is_empty()) {
        if session.token(signal)?.as_deref() != Some(token) {
            return Some("foreign");
        }
        let windows = session.windows(signal)?;
        if session.token(signal)?.as_deref() != Some(token) {
            return None;
        }
        if entry["definitionHash"].is_string()
            && !processes.is_empty()
            && processes
                .iter()
                .all(|p| windows.iter().any(|w| p["windowName"] == *w))
        {
            "owned-healthy"
        } else {
            "owned-stale"
        }
    } else if session.count > processes.len()
        && session.created <= timestamp(entry["updatedAt"].as_str()?)?
        && Path::new(&session.path) == Path::new(&source.root).canonicalize().ok()?
    {
        "legacy-owned"
    } else {
        "foreign"
    };
    (mux::lookup(name, signal)?? == session).then_some(result)
}

pub(super) fn fill(
    row: &mut Value,
    source: &Source,
    entry: &Value,
    snapshot: Option<&Snapshot>,
    signal: &AtomicUsize,
) {
    row["attention"] = Value::Null;
    let Some(status) = inspect(source, entry, signal) else {
        return;
    };
    if !compose::lifecycle_records(&source.dir).is_some_and(|rows| rows.contains(entry)) {
        return;
    }
    row["ownership"] = status.into();
    match status {
        "foreign" => row["attention"] = "ownership_unverified".into(),
        "absent" => row["attention"] = "session_absent_review_state".into(),
        _ => {
            let Some(snapshot) = snapshot else {
                return;
            };
            let processes = entry["processes"].as_array().into_iter().flatten();
            let number = |value: &Value| {
                value
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|&n| n > 1)
            };
            let (groups, members) = snapshot.lifecycle_members(
                processes.map(|p| (number(&p["panePid"]), number(&p["processGroupId"]))),
            );
            row["processGroupIds"] = json!(groups);
            row["observedPids"] = json!(members.iter().map(|r| r.pid).collect::<Vec<_>>());
            row["liveCpuTimeMs"] = json!(members.iter().map(|r| r.cpu_ms).sum::<f64>());
            row["liveRssBytes"] = json!(
                members
                    .iter()
                    .try_fold(0_u64, |n, r| n.checked_add(r.rss_bytes))
            );
            row["elapsedMs"] = json!(members.iter().map(|r| r.elapsed_ms).reduce(f64::max));
        }
    }
}
