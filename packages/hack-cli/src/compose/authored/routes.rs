//! Authored Compose route admission and traffic verification.
mod admission;
pub(super) use admission::Transition;
mod inventory;
mod proxy;
mod traffic;

use super::{
    Engine, Error, Result,
    inventory::{Observation, Scan},
};
use crate::{
    compose::client::PROTOCOL,
    saved::compose::{
        Generation,
        routing::{Ingress, Site, claims},
    },
    settings,
};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

#[derive(Deserialize)]
pub(in crate::compose) struct Formats {
    network: String,
    proxy: String,
    inventory: String,
    target: String,
    oneoff: String,
}

#[derive(Clone, Copy)]
enum Workloads<'a> {
    Current(&'a str),
    // Before startup the previous generation can still advertise owned hosts.
    Before,
    Absent,
}

struct Routes<'a> {
    project: &'a str,
    owner: &'a str,
    workloads: Workloads<'a>,
    network: &'a str,
    proxy: &'a str,
    ip: &'a str,
    names: &'a [String],
    sites: &'a [Site],
}

fn id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

// A failed inspect may indicate a container disappeared. Only that case can
// start a fresh inventory. Budget, transport and parse errors are terminal.
trait Probe {
    fn capture(&mut self, args: &[&str]) -> Result<Option<Vec<u8>>>;

    fn read(&mut self, args: &[&str]) -> Result<Vec<u8>> {
        self.capture(args)?.ok_or(Error::Probe)
    }
    fn containers(&mut self, filters: &[&str]) -> Result<Vec<String>> {
        let mut args = vec!["container", "ls"];
        args.extend_from_slice(filters);
        args.extend(["--format", "{{json .ID}}"]);
        let mut ids = BTreeSet::new();
        for raw in lines(&self.read(&args)?) {
            let key: String = serde_json::from_slice(raw).map_err(|_| Error::Probe)?;
            if !id(&key) || !ids.insert(key) {
                return Err(Error::Ownership);
            }
        }
        Ok(ids.into_iter().collect())
    }
}

fn lines(raw: &[u8]) -> impl Iterator<Item = &[u8]> {
    raw.trim_ascii().split_inclusive(|b| *b == b'\n')
}

fn batch<'a>(format: &'a str, ids: &'a [String]) -> Vec<&'a str> {
    let mut args = vec!["container", "inspect", "--format", format];
    args.extend(ids.iter().map(String::as_str));
    args
}

impl<G> Probe for Scan<'_, G> {
    fn capture(&mut self, args: &[&str]) -> Result<Option<Vec<u8>>> {
        Scan::capture(self, args)
    }
}

type Identity = BTreeSet<(String, String)>;

fn identity(obs: &Observation) -> Result<Identity> {
    obs.containers
        .iter()
        .filter(|c| !c.oneoff)
        .map(|c| {
            if c.previous {
                return Err(Error::Replaced);
            }
            Ok((c.service.clone(), c.id.clone()))
        })
        .collect()
}

/// Keep the original claim files, target identities and routing receipt for
/// the whole effect. Reopening by path could adopt a replacement store.
pub(super) struct Saved<'a> {
    ingress: &'a Ingress,
    store: claims::Store,
    routes: Routes<'a>,
    retained: Identity,
}
impl<'a> Saved<'a> {
    pub(super) fn bind(g: &'a Generation, engine: &Engine, observed: &Observation) -> Result<Self> {
        let ingress = g.ingress.as_ref().ok_or(Error::Routing)?;
        let binding = &ingress.binding;
        if g.projection_id.is_none()
            || !engine.matches_id(&binding.engine_id)
            || observed.containers.iter().any(|c| c.oneoff)
        {
            return Err(Error::Routing);
        }
        let store = claims::Store::existing(
            &settings::home().ok_or(Error::Routing)?,
            binding.clone(),
            claims::Owner {
                compose_project: g.name.clone(),
                owner_token: g.owner.clone(),
            },
        )
        .ok_or(Error::Routing)?;
        let routes = Routes {
            project: &g.name,
            owner: &g.owner,
            workloads: Workloads::Current(&g.generation),
            network: &binding.network_id,
            proxy: &binding.proxy_id,
            ip: &ingress.proxy_ip,
            names: &ingress.names,
            sites: &ingress.sites,
        };
        Ok(Self {
            ingress,
            store,
            routes,
            retained: identity(observed)?,
        })
    }
    fn claims(&mut self) -> Result<()> {
        self.store
            .verify_active(
                &self.ingress.reference,
                self.routes.names,
                self.routes.sites,
            )
            .ok_or(Error::Routing)
    }
    pub(super) fn unchanged(&self, observed: &Observation) -> Result<()> {
        if self.retained != identity(observed)? {
            return Err(Error::Replaced);
        }
        Ok(())
    }
    pub(super) fn verify(&mut self, engine: &mut Engine, budget: Duration) -> Result<()> {
        self.claims()?;
        self.routes.prove(engine, Instant::now() + budget)?;
        self.claims()
    }
}

impl Routes<'_> {
    fn prove(&self, engine: &mut Engine, deadline: Instant) -> Result<()> {
        engine.confirm_until(deadline)?;
        let formats = &PROTOCOL.authored_routes;
        let mut probe = Scan::new(engine, deadline);
        self.ingress(&mut probe, formats)
            .map_err(|_| Error::Routing)?;
        self.inventory(&mut probe, formats)
            .map_err(|_| Error::Routing)?;
        loop {
            engine.confirm_until(deadline)?;
            let mut probe = Scan::new(engine, deadline);
            if self
                .active(&mut probe, formats)
                .map_err(|_| Error::Routing)?
            {
                return engine.confirm_until(deadline);
            }
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or(Error::Routing)?;
            std::thread::sleep(remaining.min(Duration::from_millis(500)));
        }
    }
}

mod retirement;
pub(super) use retirement::{StopProof, retire};

pub(super) fn unexposed(engine: &Engine, id: &str) -> Result<()> {
    let mut probe = Scan::new(engine, Instant::now() + Duration::from_secs(15));
    traffic::unexposed(&mut probe, &PROTOCOL.authored_routes, id)
}

#[cfg(test)]
mod tests;
