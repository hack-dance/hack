//! During an on-failure restart Docker first detaches the container, then
//! briefly lists an endpoint keyed by ep-… before the same container rejoins.
//! Neither a missing ID nor a placeholder counts as membership.
use super::{
    BTreeSet, Container, Error, Inspection, Network, Observation, Result, Value, digest, field,
    require,
};

#[cfg(test)]
mod tests;

fn live(c: &Container) -> bool {
    matches!(c.status.as_str(), "running" | "restarting")
}

impl Network {
    pub(super) fn observe(
        row: &Value,
        containers: &[Container],
        project: &str,
        retrying: &BTreeSet<String>,
    ) -> Result<Self> {
        let name = field(row, "name")?;
        let entries = row["containers"].as_object().ok_or(Error::Ownership)?;
        let mut network = Self {
            id: field(row, "id")?.into(),
            members: BTreeSet::new(),
            waiting: BTreeSet::new(),
            placeholders: BTreeSet::new(),
        };
        let default = !retrying.is_empty() && name == format!("{project}_default");
        for c in containers.iter().filter(|c| c.endpoints.contains_key(name)) {
            if entries.contains_key(&c.id) {
                network.members.insert(c.id.clone());
            } else if default
                && live(c)
                && !c.previous
                && !c.oneoff
                && c.endpoints.len() == 1
                && retrying.contains(&c.service)
                && c.name == format!("{project}-{}-1", c.service)
            {
                network.waiting.insert(c.id.clone());
            }
        }
        for (key, entry) in entries {
            if digest(key) {
                require(network.members.contains(key))?;
                continue;
            }
            require(key.starts_with("ep-") && !network.waiting.is_empty())?;
            let owner = field(entry, "Name")?;
            let mut matches = containers.iter().filter(|c| c.name == owner);
            let c = matches.next().ok_or(Error::Ownership)?;
            require(
                matches.next().is_none()
                    && network.waiting.contains(&c.id)
                    && network.placeholders.insert(c.id.clone()),
            )?;
        }
        Ok(network)
    }
}

impl Observation {
    fn running_gap(&self, network: &Network) -> bool {
        self.containers
            .iter()
            .any(|c| c.status == "running" && network.waiting.contains(&c.id))
    }

    pub(super) fn confirm(&self, next: Self) -> Result<Inspection> {
        require(self.networks.len() == next.networks.len())?;
        let mut waiting = false;
        let mut transient = false;
        for (name, first) in &self.networks {
            let second = next.networks.get(name).ok_or(Error::Ownership)?;
            require(first.id == second.id && first.placeholders.is_disjoint(&second.placeholders))?;
            for id in &second.placeholders {
                let before = self
                    .containers
                    .iter()
                    .find(|c| &c.id == id)
                    .ok_or(Error::Ownership)?;
                require(
                    live(before)
                        && next.containers.iter().any(|c| {
                            c.id == before.id
                                && c.name == before.name
                                && c.service == before.service
                        }),
                )?;
            }
            require(
                first
                    .members
                    .symmetric_difference(&second.members)
                    .all(|id| first.waiting.contains(id) || second.waiting.contains(id)),
            )?;
            if !first.waiting.is_empty() || !second.waiting.is_empty() {
                waiting = true;
                transient |= self.running_gap(first)
                    || next.running_gap(second)
                    || !second.placeholders.is_empty();
            }
        }
        Ok(if transient {
            Inspection::Transient
        } else if waiting {
            Inspection::Restarting
        } else {
            Inspection::Settled(next)
        })
    }
}
