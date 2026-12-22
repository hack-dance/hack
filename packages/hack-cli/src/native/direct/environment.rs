//! Advisory environment state shared with the TypeScript frontends.
//! Only managed values participate. Generated metadata, command arguments,
//! shell substitutions and unrelated service outputs never enter the file.
use super::{Client, Run, Store, input::Input};
use crate::{
    cli::Invocation,
    compose::{EnvironmentReport, ImageFingerprint, direct_freshness},
    saved::{EnvRecord, direct::Operation},
};
use hack_runtime_core::Hex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    version: u8,
    owner: String,
    run: String,
    selection: Value,
    fingerprint: Value,
}

fn parse(bytes: &[u8], store: &Store) -> Option<(Entry, ImageFingerprint)> {
    let entry: Entry = serde_json::from_slice(bytes).ok()?;
    if entry.version != 1
        || entry.owner != store.environment_owner()
        || entry.run.len() != 32
        || !entry
            .run
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || if store.authored() {
            !crate::authored::valid_environment_record(bytes)
        } else {
            entry.selection.as_object()?.keys().any(|k| k != "overlay")
        }
    {
        return None;
    }
    if let Some(value) = entry.selection.get("overlay").filter(|v| !v.is_null()) {
        let name = value.as_str()?;
        if name.len() > 128 || crate::config::overlay(name)?? != name {
            return None;
        }
    }
    let fingerprint = ImageFingerprint::read(&entry.fingerprint)?;
    Some((entry, fingerprint))
}
fn active(store: &Store, run: &Run) -> Option<(EnvRecord, ImageFingerprint)> {
    let record = store.environment_record()?;
    let (entry, fingerprint) = parse(record.bytes()?, store)?;
    if entry.run != run.run
        || (store.authored()
            && entry.selection
                != json!({"overlay":run.effective_env_name, "profiles":run.profiles}))
        || entry
            .selection
            .get("overlay")
            .is_some_and(|v| v != &json!(run.effective_env_name))
    {
        return None;
    }
    record.check()?;
    Some((record, fingerprint))
}

pub(super) fn record(store: &Store, lock: &Operation, run: &Run, input: &Input) -> Option<()> {
    if store.run() != Some(run)
        || input.name != run.effective_env_name
        || store.authored() != input.compose().is_none()
    {
        return None;
    }
    let mut salt = [0_u8; 16];
    getrandom::fill(&mut salt).ok()?;
    let mut services = BTreeMap::new();
    for name in &input.services {
        if crate::compose::service_name(name) {
            let digest = crate::compose::service_digest(
                &salt,
                input.managed.get(name).unwrap_or(&Default::default()),
            )?;
            services.insert(name, digest);
        }
    }
    let mut selection = json!({"overlay":input.name});
    if store.authored() {
        selection["profiles"] = json!(run.profiles);
    }
    let mut bytes = serde_json::to_vec(&json!({
        "version":1, "owner":store.environment_owner(), "run":run.run, "selection":selection,
        "fingerprint":{"version":1, "salt":format!("{:x}",Hex(salt)), "services":services}
    }))
    .ok()?;
    bytes.push(b'\n');
    parse(&bytes, store)?;
    store.save_environment_record(lock, &bytes, |prior| parse(prior, store).is_some())
}

pub(super) fn forget(store: &Store, lock: &Operation, run: &Run) -> Option<()> {
    let (record, _) = active(store, run)?;
    store.forget_environment_record(lock, &record)
}

pub(super) fn warning(store: &Store, run: &Run, service: &str, input: &Input) -> Option<String> {
    warning_for(
        store,
        run,
        service,
        input.managed.get(service).unwrap_or(&BTreeMap::new()),
    )
}

pub(super) fn warning_for(
    store: &Store,
    run: &Run,
    service: &str,
    values: &super::input::Values,
) -> Option<String> {
    let (receipt, record) = active(store, run)?;
    if !record.changed(service, values)? {
        return None;
    }
    receipt.check()?;
    Some(format!(
        "WARNING: Env for service \"{service}\" changed since it started; the running service still uses the env it started with. Run `hack restart` to apply the current env.\n"
    ))
}

pub(super) fn describe(
    client: &Client<'_>,
    store: &Store,
    run: &Run,
    cmd: &Invocation,
    running: HashSet<&str>,
) -> Option<EnvironmentReport> {
    if running.is_empty() {
        return None;
    }
    let (receipt, record) = active(store, run)?;
    let graph = if store.authored() {
        Some(crate::config::GraphPlan::for_start(
            client.project,
            client.branch,
            &run.profiles,
            Some(run.effective_env_name.clone()),
            client.signal,
        )?)
    } else {
        None
    };
    let result = direct_freshness(
        client.project,
        cmd,
        client.branch,
        run.effective_env_name.clone(),
        (&receipt, &record, graph.as_ref()),
        running,
        client.signal,
    )?;
    receipt.check()?;
    Some(result)
}
