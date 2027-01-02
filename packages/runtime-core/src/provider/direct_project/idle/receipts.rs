//! A shutdown receipt alone cannot authorize a switch. Match each terminal
//! publication to the original owner, and reject live or incomplete generations.
use super::{Proof, Result, absent, changed, hex, require, state};
use crate::{
    Candidate,
    provider::{
        direct_project::routes,
        shared_https::{Binding, Configuration, Lease},
    },
};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

type Owners = BTreeMap<String, super::ownership::Owner>;

// Match the release writer in hack-cli/native/https/storage.rs.
const RELEASE_LIMIT: u64 = 16_384;

// Direct frontends publish the v2 token in saved/direct/lifetime.rs.
// Refuse other protocols rather than guessing at their terminal conditions.
#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Finalization {
    version: u8,
    scope: String,
    run: String,
    namespace: String,
    owner: String,
    plan_id: String,
    pid: i32,
    birth: Option<String>,
    attempt: String,
    #[serde(deserialize_with = "Option::deserialize")]
    https_port: Option<u16>,
}

fn completed(proof: &mut Proof, root: &Path, owners: &Owners) -> Result<()> {
    if absent(root)? {
        return Ok(());
    }
    for scope in proof.visit(root)? {
        require(hex(&scope, 64))?;
        let dir = root.join(&scope);
        for run in proof.visit(&dir)? {
            require(hex(&run, 32))?;
            let path = dir.join(&run);
            let files = proof.visit(&path)?;
            let terminal = if files.contains("completed.json") {
                "completed.json"
            } else {
                "recovered.json"
            };
            require(files.len() == 2 && files.contains("active.json") && files.contains(terminal))?;
            let read = |name| state::read_bounded::<Finalization>(&path.join(name), 8192);
            let token = read("active.json")?;
            let owner = owners.get(&token.namespace).ok_or_else(changed)?;
            require(
                token == read(terminal)?
                    && token.version == 2
                    && token.scope == scope
                    && token.run == run
                    && token.owner == owner.token
                    && token.pid > 0
                    && token.https_port != Some(0)
                    && token
                        .birth
                        .as_ref()
                        .is_none_or(|birth| !birth.is_empty() && birth.len() <= 32)
                    && hex(&token.attempt, 32)
                    && hex(&token.plan_id, 64)
                    && (owner.run.as_ref() != Some(&run)
                        || owner.plan.as_ref() == Some(&token.plan_id)),
            )?;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Release {
    version: u8,
    identity: Lease,
    binding: Binding,
    final_owner: bool,
}

pub(super) fn retired(
    proof: &mut Proof,
    root: &Path,
    generation: String,
    candidate: &Candidate,
    owners: &Owners,
    outstanding: &mut BTreeSet<&str>,
) -> Result<Configuration> {
    require(hex(&generation, 32))?;
    let dir = root.join(&generation);
    let mut names = proof.visit(&dir)?;
    require(names.remove("owner-retired.json"))?;
    let mut value: serde_json::Value =
        state::read_bounded(&dir.join("owner-retired.json"), RELEASE_LIMIT)?;
    require(value.as_object_mut().and_then(|map| map.remove("retired")) == Some(true.into()))?;
    let config: Configuration = serde_json::from_value(value).map_err(|_| changed())?;
    require(
        config.valid()
            && config.owner_generation == generation
            && config.binding.pool.direct()
            && config.binding.runtime.home == candidate.checkout
            && config.binding.pool.owner == routes::binding(candidate)?.0,
    )?;
    let mut final_count = 0;
    for name in names {
        let record: Release = state::read_bounded(&dir.join(&name), RELEASE_LIMIT)?;
        let id = &record.identity;
        let owner = owners.get(&id.namespace).ok_or_else(changed)?;
        require(
            record.version == 1
                && config.binding == record.binding
                && config.owns(id)
                && id.attempt == owner.token
                && name == format!("{}.json", id.lease_id),
        )?;
        if owner.run.as_ref() == Some(&id.run) {
            require(owner.plan.as_ref() == Some(&id.plan_id))?;
            outstanding.remove(id.namespace.as_str());
        }
        final_count += usize::from(record.final_owner);
    }
    require(final_count == 1)?;
    Ok(config)
}

pub(super) fn check(proof: &mut Proof, candidate: &Candidate, owners: &Owners) -> Result<()> {
    completed(
        proof,
        &candidate.state_root.join("frontend-finalization"),
        owners,
    )?;
    let authority = routes::authority_socket(candidate)?;
    let parent = authority.parent().ok_or_else(changed)?;
    if !absent(parent)? {
        proof.only(parent, &[], &[])?;
    } else {
        proof.missing(parent.to_owned())?;
    }
    let mut outstanding: BTreeSet<_> = owners
        .values()
        .filter(|owner| owner.https && !owner.routes.is_empty())
        .map(|owner| owner.namespace.as_str())
        .collect();
    let storage = candidate.checkout.join("native-https");
    if absent(&storage)? {
        return require(outstanding.is_empty());
    }
    for component in ["routes", "certificate-admission"] {
        require(!absent(
            &candidate.state_root.join("direct").join(component),
        )?)?;
    }
    proof.only(&storage, &["data", "released-leases"], &[])?;
    let root = storage.join("released-leases");
    let names = proof.visit(&root)?;
    require(!names.is_empty())?;
    let mut checked = BTreeSet::new();
    for generation in names {
        let config = retired(
            proof,
            &root,
            generation,
            candidate,
            owners,
            &mut outstanding,
        )?;
        let binding = &config.binding;
        if checked.insert((
            binding.caddy_binary.clone(),
            binding.frontend.binary.clone(),
        )) {
            // A receipt cannot prove process absence on an unsupported host.
            #[cfg(not(target_os = "macos"))]
            return Err(changed());
            #[cfg(target_os = "macos")]
            crate::provider::shared_https_recovery::prove_quiescence(
                &config,
                &candidate.checkout,
                None,
            )?;
        }
    }
    require(outstanding.is_empty())
}
