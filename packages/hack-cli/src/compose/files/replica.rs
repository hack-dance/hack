//! An engine may host several checkouts with the same project name.
//! Check ownership before ranking, then pin the read to the full ID.
use super::{
    Client, Error, INVALID, PROTOCOL, Result, digest, lines, request, row, target::Target,
};
use crate::settings;
use indexmap::IndexSet;
use serde_json::Value;
use std::path::Path;

const MISSING: Error = Error::Closed(
    "E_SERVICE_NOT_FOUND",
    "No running container for this Compose service in the selected checkout.",
);

fn owned(raw: &Value, dir: &Path, service: &str, expected: Option<&str>) -> Option<u64> {
    if raw["service"] != service
        || raw["state"] != "running"
        || raw["oneOff"] != "False"
        || expected.is_some_and(|name| raw["project"] != name)
    {
        return None;
    }
    let number = match &raw["number"] {
        Value::String(s) => settings::trim(s).parse::<u64>().ok()?,
        n => n.as_u64()?,
    };
    let path = Path::new(raw["workingDir"].as_str()?);
    if !(1..=9_007_199_254_740_991).contains(&number) || !path.is_absolute() {
        return None;
    }
    (settings::absolute(path)?.canonicalize().ok()? == dir).then_some(number)
}

pub(super) fn running(client: &Client, target: &Target, service: &str) -> Result<(String, Value)> {
    let mut compose = client.compose(target.name.as_deref());
    compose.args([
        "--profile",
        "*",
        "ps",
        "--quiet",
        "--no-trunc",
        "--status",
        "running",
        "--orphans=false",
        service,
    ]);
    let listed = request(client, &mut compose)?;
    if listed.code != 0 {
        return Err(Error::compose(
            "Could not read running Compose services. Check the Compose configuration and Docker connection.",
        ));
    }
    let ids = lines(&listed.bytes)?.collect::<IndexSet<_>>();
    if ids.is_empty() {
        return Err(MISSING);
    }
    if !ids.iter().all(|id| digest(id)) {
        return Err(INVALID);
    }
    let mut inspect = client.helper(&[
        "inspect",
        "--type",
        "container",
        "--format",
        &PROTOCOL.files.inspect,
    ]);
    let result = request(client, inspect.args(&ids))?;
    if result.code != 0 {
        return Err(Error::compose(
            "Could not inspect the running service. Refresh and try again.",
        ));
    }
    let mut best: Option<(u64, String, Value)> = None;
    for line in lines(&result.bytes)? {
        let raw = row(line)?;
        let id = raw["id"]
            .as_str()
            .filter(|id| ids.contains(*id))
            .ok_or(INVALID)?;
        if let Some(number) = owned(&raw, client.cwd, service, target.expected.as_deref())
            && best
                .as_ref()
                .is_none_or(|(n, key, _)| (number, id) < (*n, key.as_str()))
        {
            best = Some((number, id.to_owned(), raw));
        }
    }
    best.map(|(_, id, raw)| (id, raw)).ok_or(MISSING)
}
