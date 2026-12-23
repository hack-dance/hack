//! A claim attempt belongs to one publication. Roll it back while no
//! engine effects are possible. After arming, only fresh whole-owner
//! recovery can retire an interrupted start.
use super::{
    Engine, Error, Generation, Ingress, PROTOCOL, Result, Routes, Scan, Workloads, claims,
    settings, traffic,
};
use crate::saved::compose::{Mutation, routing};
use hack_config_compiler::routing::RoutingResolution;
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Instant};

enum Phase {
    Reserved,
    Armed,
    Complete,
}

pub(in crate::compose::authored) struct Transition {
    pub generation: String,
    extension: Value,
    store: claims::Store,
    attempt: claims::Attempt,
    phase: Phase,
}

impl Drop for Transition {
    fn drop(&mut self) {
        // If finalization fails leave the durable intent for recovery.
        match self.phase {
            Phase::Reserved => {
                let _ = self.store.rollback(&self.attempt);
            }
            Phase::Armed => {
                let _ = self.store.retain(&self.attempt);
            }
            Phase::Complete => {}
        }
    }
}

impl Transition {
    pub(in crate::compose::authored) fn acquire(
        engine: &mut Engine<'_, ()>,
        writer: &Mutation,
        project: &str,
        previous: Option<&Ingress>,
        resolution: Option<&RoutingResolution>,
        deadline: Instant,
    ) -> Result<Option<Self>> {
        if previous.is_none() && resolution.is_none() {
            return Ok(None);
        }
        let sites = match resolution {
            Some(plan) => routing::planned(plan).ok_or(Error::Routing)?,
            None => Vec::new(),
        };
        let owner = writer.owner().ok_or(Error::State)?;
        let generation = writer.reserve().ok_or(Error::State)?;
        let names: Vec<_> = sites
            .iter()
            .chain(previous.into_iter().flat_map(|prior| &prior.sites))
            .flat_map(|site| site.hostnames.iter().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let formats = &PROTOCOL.authored_routes;
        let engine_id = engine.ingress_id(deadline)?;
        let mut scan = Scan::new(engine, deadline);
        let ep = traffic::discover(&mut scan, formats).map_err(|_| Error::Routing)?;
        let binding = claims::Binding {
            engine_id,
            network_id: ep.network,
            proxy_id: ep.proxy,
        };
        if previous.is_some_and(|p| p.binding != binding || p.proxy_ip != ep.ip) {
            return Err(Error::Routing);
        }
        let mut store = claims::Store::open(
            &settings::home().ok_or(Error::Routing)?,
            binding.clone(),
            claims::Owner {
                compose_project: project.to_owned(),
                owner_token: owner.to_owned(),
            },
        )
        .ok_or(Error::Routing)?;
        if let Some(p) = previous {
            store
                .verify_active(&p.reference, &p.names, &p.sites)
                .ok_or(Error::Routing)?;
        }
        Routes {
            project,
            owner,
            workloads: Workloads::Before,
            network: &binding.network_id,
            proxy: &binding.proxy_id,
            ip: &ep.ip,
            names: &names,
            sites: &sites,
        }
        .inventory(&mut scan, formats)
        .map_err(|_| Error::Routing)?;
        engine.confirm_until(deadline)?;
        writer.check().ok_or(Error::State)?;
        let attempt = store.acquire(&generation, &names).ok_or(Error::Routing)?;
        let mut extension = json!({"version":1,"binding":binding,"reference":attempt.reference,
            "hostnames":names,"routes":sites,"resolution":resolution});
        extension["binding"]["proxyIp"] = ep.ip.into();
        Ok(Some(Self {
            generation,
            extension,
            store,
            attempt,
            phase: Phase::Reserved,
        }))
    }

    pub(in crate::compose::authored) fn metadata(&self) -> &Value {
        &self.extension
    }

    fn current<'a>(&self, g: &'a Generation) -> Result<Routes<'a>> {
        let ingress = g.ingress.as_ref().ok_or(Error::Routing)?;
        if g.generation != self.generation || ingress.reference != self.attempt.reference {
            return Err(Error::Routing);
        }
        Ok(Routes {
            project: &g.name,
            owner: &g.owner,
            workloads: Workloads::Current(&g.generation),
            network: &ingress.binding.network_id,
            proxy: &ingress.binding.proxy_id,
            ip: &ingress.proxy_ip,
            names: &ingress.names,
            sites: &ingress.sites,
        })
    }

    pub(in crate::compose::authored) fn before(
        &self,
        engine: &mut Engine,
        deadline: Instant,
    ) -> Result<()> {
        let mut routes = self.current(engine.generation)?;
        routes.workloads = Workloads::Before;
        let formats = &PROTOCOL.authored_routes;
        let mut scan = Scan::new(engine, deadline);
        routes
            .ingress(&mut scan, formats)
            .map_err(|_| Error::Routing)?;
        routes
            .inventory(&mut scan, formats)
            .map_err(|_| Error::Routing)?;
        engine.confirm_until(deadline)
    }
    pub(in crate::compose::authored) fn arm(
        &mut self,
        engine: &mut Engine,
        deadline: Instant,
    ) -> Result<()> {
        self.before(engine, deadline)?;
        self.store.arm(&self.attempt).ok_or(Error::Routing)?;
        self.phase = Phase::Armed;
        Ok(())
    }
    pub(in crate::compose::authored) fn ready(
        &self,
        engine: &mut Engine,
        deadline: Instant,
    ) -> Result<()> {
        self.current(engine.generation)?.prove(engine, deadline)
    }
    pub(in crate::compose::authored) fn complete(
        &mut self,
        engine: &mut Engine,
        deadline: Instant,
        check: impl Fn(&Engine) -> bool,
    ) -> Result<()> {
        let routes = self.current(engine.generation)?;
        let keep: Vec<_> = routes
            .sites
            .iter()
            .flat_map(|s| s.hostnames.iter().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.store
            .complete(&self.attempt, || {
                check(engine) && routes.prove(engine, deadline).is_ok() && check(engine)
            })
            .ok_or(Error::Routing)?;
        self.phase = Phase::Complete;
        self.store
            .retire(claims::Retirement::Release(&keep), |retired| {
                let names: Vec<_> = routes
                    .names
                    .iter()
                    .chain(retired)
                    .cloned()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let final_routes = Routes {
                    names: &names,
                    ..routes
                };
                check(engine) && final_routes.prove(engine, deadline).is_ok() && check(engine)
            })
            .ok_or(Error::Routing)
    }
}
