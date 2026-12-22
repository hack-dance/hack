//! A saved reference grants stop authority only. Recheck both the original
//! ingress and the absence of every retiring name before changing any claim.
use super::{Engine, Error, Generation, Ingress, Result, Routes, Workloads, claims, settings};
use std::time::Instant;

#[derive(Clone, Copy)]
pub(in crate::compose::authored) enum StopProof {
    Verify,
    Recover,
    Release,
}

pub(in crate::compose::authored) fn retire(
    g: &Generation,
    engine: &mut Engine,
    proof: StopProof,
    deadline: Instant,
    mut empty: impl FnMut(&Engine) -> bool,
) -> Result<()> {
    let mut groups: Vec<Vec<&Ingress>> = Vec::new();
    for ingress in g
        .previous
        .as_deref()
        .into_iter()
        .chain([g])
        .filter_map(|v| v.ingress.as_ref())
    {
        if let Some(group) = groups
            .iter_mut()
            .find(|v| v[0].binding == ingress.binding && v[0].proxy_ip == ingress.proxy_ip)
        {
            group.push(ingress);
        } else {
            groups.push(vec![ingress]);
        }
    }
    for group in groups {
        let first = group[0];
        let binding = &first.binding;
        if !engine.matches_id(&binding.engine_id) {
            return Err(Error::StopRouting);
        }
        let mut store = claims::Store::existing(
            &settings::home().ok_or(Error::StopRouting)?,
            binding.clone(),
            claims::Owner {
                compose_project: g.name.clone(),
                owner_token: g.owner.clone(),
            },
        )
        .ok_or(Error::StopRouting)?;
        let mut references = Vec::new();
        for saved in group {
            store
                .reopen(&saved.reference, &saved.names, false)
                .ok_or(Error::StopRouting)?;
            references.push(saved.reference.clone());
        }
        let mode = match proof {
            StopProof::Verify => claims::Retirement::Verify(&references),
            StopProof::Recover => claims::Retirement::Recover(&references),
            StopProof::Release => claims::Retirement::Release(&[]),
        };
        store
            .retire(mode, |names| {
                let routes = Routes {
                    project: &g.name,
                    owner: &g.owner,
                    workloads: Workloads::Absent,
                    network: &binding.network_id,
                    proxy: &binding.proxy_id,
                    ip: &first.proxy_ip,
                    names,
                    sites: &[],
                };
                routes.prove(engine, deadline).is_ok()
                    && empty(engine)
                    && engine.confirm_until(deadline).is_ok()
            })
            .ok_or(Error::StopRouting)?;
    }
    Ok(())
}
