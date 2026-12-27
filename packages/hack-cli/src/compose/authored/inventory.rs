//! Inspect only the projected Docker fields. Reconcile each inventory by ID,
//! then require the same topology and selected names after a second scan.
mod settlement;
use super::{Error, Result, engine::Engine, readiness};
use crate::{compose::client::PROTOCOL, process::Task, saved::compose::Generation};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
pub(in crate::compose) struct Formats {
    container: Format,
    network: Format,
    volume: Format,
}
#[derive(Deserialize)]
struct Format {
    list: String,
    inspect: String,
}

#[derive(PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    name: String,
    project: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Container,
    Volume,
    Network,
}
impl Kind {
    fn fields(self) -> (&'static str, &'static Format) {
        let formats = &PROTOCOL.authored;
        match self {
            Self::Container => ("container", &formats.container),
            Self::Volume => ("volume", &formats.volume),
            Self::Network => ("network", &formats.network),
        }
    }
}

// Carry every active bridge through replacement. Recovery may retire the
// union of two generations, but never conflicting policies on the same name.
pub(super) fn policies(g: &Generation, retiring: bool) -> Result<BTreeMap<&str, bool>> {
    let mut result: BTreeMap<_, _> = g
        .networks
        .iter()
        .map(|(key, internal)| (key.as_str(), *internal))
        .collect();
    if let Some(previous) = g.previous.as_deref().filter(|p| !p.stopped) {
        for (key, policy) in &previous.networks {
            match result.get(key.as_str()) {
                Some(current) if current == policy => (),
                None if retiring => {
                    result.insert(key, *policy);
                }
                _ => return Err(Error::NetworkTransition),
            }
        }
    }
    Ok(result)
}

type Endpoints = BTreeMap<String, Endpoint>;

type Index = BTreeMap<String, Entry>;

pub(super) fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
fn name(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn require(valid: bool) -> Result<()> {
    if valid { Ok(()) } else { Err(Error::Ownership) }
}

pub(super) struct Scan<'a, G = &'a Generation> {
    engine: &'a Engine<'a, G>,
    deadline: Instant,
    remaining: usize,
    readiness: Option<readiness::Read>,
}

impl<'a, G> Scan<'a, G> {
    pub(super) fn new(engine: &'a Engine<'a, G>, deadline: Instant) -> Self {
        Self {
            engine,
            deadline,
            remaining: 8 * 1024 * 1024,
            readiness: None,
        }
    }
    pub(super) fn capture(&mut self, args: &[&str]) -> Result<Option<Vec<u8>>> {
        let mut cmd = self.engine.command(args)?;
        let started = Instant::now();
        let remaining = self
            .deadline
            .checked_duration_since(started)
            .filter(|limit| !limit.is_zero())
            .ok_or(Error::ProbeTimeout)?;
        let limit = self
            .readiness
            .map_or(remaining, |read| read.limit(args, remaining));
        let result = Task::capture_bounded(
            &mut cmd,
            &[],
            self.engine.client.signal,
            limit,
            self.remaining,
            16384,
        )
        .map_err(|e| match e.kind() {
            io::ErrorKind::TimedOut => {
                if let Some(read) = self.readiness {
                    self.engine
                        .check()
                        .err()
                        .unwrap_or_else(|| read.timeout(args, started))
                } else {
                    Error::ProbeTimeout
                }
            }
            io::ErrorKind::InvalidData => Error::Budget,
            _ => Error::Probe,
        })?;
        self.engine.check()?;
        self.remaining = self
            .remaining
            .checked_sub(result.stdout.len())
            .ok_or(Error::Budget)?;
        Ok(result.status.success().then_some(result.stdout))
    }
}
impl Scan<'_> {
    fn read(&mut self, args: &[&str]) -> Result<Vec<Value>> {
        self.capture(args)?
            .ok_or(Error::Probe)?
            .split(|b| *b == b'\n')
            .map(<[u8]>::trim_ascii)
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).map_err(|_| Error::Probe))
            .collect()
    }

    fn list(&mut self, kind: Kind) -> Result<Index> {
        let (key, format) = kind.fields();
        let mut args = vec![key, "ls"];
        if kind == Kind::Container {
            args.push("--all");
        }
        if kind != Kind::Volume {
            args.push("--no-trunc");
        }
        args.extend(["--format", &format.list]);
        let mut selected = Index::new();
        let mut ids = BTreeSet::new();
        let generation = self.engine.generation;
        let mut expected = BTreeSet::new();
        match kind {
            Kind::Container => expected.extend(
                generation
                    .workloads
                    .keys()
                    .map(|service| format!("{}-{service}-1", generation.name)),
            ),
            Kind::Network => {
                expected.extend(generation.networks.keys().cloned());
                if let Some(prior) = generation.previous.as_ref().filter(|p| !p.stopped) {
                    expected.extend(prior.networks.keys().cloned());
                }
            }
            Kind::Volume => expected.extend(generation.volumes.names().cloned()),
        }
        for raw in self.read(&args)? {
            let entry: Entry = serde_json::from_value(raw).map_err(|_| Error::Ownership)?;
            require(if kind == Kind::Volume {
                entry.id == entry.name
            } else {
                digest(&entry.id)
            })?;
            require(ids.insert(entry.id.clone()))?;
            if entry.project == generation.name || expected.contains(&entry.name) {
                require(name(&entry.name))?;
                selected.insert(entry.id.clone(), entry);
            }
        }
        Ok(selected)
    }

    fn inspect(&mut self, kind: Kind, selected: &Index) -> Result<Vec<Value>> {
        let (key, format) = kind.fields();
        let generation = self.engine.generation;
        let mut output = vec![];
        let ids = selected.keys().map(String::as_str).collect::<Vec<_>>();
        for part in ids.chunks(16384 / 65) {
            let mut args = vec![key, "inspect", "--format", &format.inspect];
            args.extend_from_slice(part);
            let mut expected: BTreeSet<_> = part.iter().copied().collect();
            for row in self.read(&args)? {
                let id = field(&row, "id")?;
                require(expected.remove(id))?;
                let entry = &selected[id];
                let resource = field(&row, "name")?;
                require(if kind == Kind::Container {
                    resource.strip_prefix('/') == Some(entry.name.as_str())
                } else {
                    resource == entry.name
                })?;
                require(
                    entry.project == generation.name
                        && row["project"] == generation.name
                        && row["version"] == "1"
                        && row["instance"] == generation.name
                        && row["owner"] == generation.owner,
                )?;
                output.push(row);
            }
            require(expected.is_empty())?;
        }
        Ok(output)
    }
}

fn field<'r>(row: &'r Value, key: &str) -> Result<&'r str> {
    row[key].as_str().ok_or(Error::Ownership)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Container {
    pub service: String,
    pub status: String,
    pub exit_code: i64,
    pub health: Option<String>,
    pub oneoff: bool,
    #[serde(skip)]
    pub previous: bool,
    #[serde(skip)]
    pub name: String,
    #[serde(skip)]
    pub id: String,
    #[serde(skip)]
    endpoints: Endpoints,
}

#[derive(PartialEq, Deserialize)]
struct Endpoint {
    #[serde(rename = "NetworkID")]
    id: Option<String>,
    #[serde(rename = "Aliases")]
    aliases: Option<Vec<String>>,
}

impl Endpoint {
    fn read(value: &Value) -> Option<Self> {
        if !value.is_object() || value.get("NetworkID").is_some_and(|id| !id.is_string()) {
            return None;
        }
        let mut endpoint: Self = serde_json::from_value(value.clone()).ok()?;
        if let Some(aliases) = &mut endpoint.aliases {
            aliases.sort();
            if aliases.iter().any(|alias| !name(alias)) || aliases.windows(2).any(|p| p[0] == p[1])
            {
                return None;
            }
        }
        Some(endpoint)
    }
}

impl Container {
    fn read(g: &Generation, row: Value) -> Result<Self> {
        require(
            row.as_object()
                .is_some_and(|o| o.len() == 13 && o.contains_key("health")),
        )?;
        let previous = row["generation"] != g.generation;
        let g = if previous {
            g.previous
                .as_deref()
                .filter(|prior| !prior.stopped && row["generation"] == prior.generation)
                .ok_or(Error::Ownership)?
        } else {
            g
        };
        let service = field(&row, "service")?;
        require(g.workloads.contains_key(service))?;
        let oneoff = match field(&row, "oneoff")? {
            "True" | "true" => true,
            "False" | "false" => false,
            _ => return Err(Error::Ownership),
        };
        let state = field(&row, "state")?;
        require(matches!(
            state,
            "created" | "restarting" | "running" | "removing" | "paused" | "exited" | "dead"
        ))?;
        let code = row["exitCode"]
            .as_i64()
            .filter(|n| (0..=9_007_199_254_740_991).contains(n))
            .ok_or(Error::Ownership)?;
        let health = &row["health"];
        require(
            health.is_null()
                || matches!(health.as_str(), Some("starting" | "healthy" | "unhealthy")),
        )?;
        let endpoints = row["networks"]
            .as_object()
            .ok_or(Error::Ownership)?
            .iter()
            .map(|(key, v)| {
                let ep = Endpoint::read(v).ok_or(Error::Ownership)?;
                Ok((key.clone(), ep))
            })
            .collect::<Result<Endpoints>>()?;
        Ok(Self {
            service: service.into(),
            status: state.into(),
            exit_code: code,
            health: health.as_str().map(String::from),
            oneoff,
            previous,
            id: field(&row, "id")?.into(),
            name: field(&row, "name")?[1..].into(),
            endpoints,
        })
    }

    fn check(
        &self,
        g: &Generation,
        networks: &BTreeMap<String, Network>,
        purpose: Purpose,
    ) -> Result<()> {
        let g = if self.previous {
            g.previous.as_deref().ok_or(Error::Ownership)?
        } else {
            g
        };
        let selected = &g.workloads[&self.service];
        let ingress = g
            .ingress
            .as_ref()
            .filter(|r| r.addresses.contains_key(&self.service));
        require(self.endpoints.len() == selected.len() + usize::from(ingress.is_some()))?;
        for (name, endpoint) in &self.endpoints {
            if let Some(id) = ingress.and_then(|r| r.endpoint(&self.service, name)) {
                require(endpoint.id.as_deref() == Some(id))?;
                self.check_aliases(endpoint, &[])?;
                continue;
            }
            let aliases = selected.get(name).ok_or(Error::Ownership)?;
            self.check_endpoint(endpoint, networks.get(name), aliases, purpose)?;
        }
        Ok(())
    }

    fn check_endpoint(
        &self,
        endpoint: &Endpoint,
        network: Option<&Network>,
        aliases: &[String],
        purpose: Purpose,
    ) -> Result<()> {
        let member = network.is_some_and(|n| n.members.contains(&self.id));
        let missing = network.is_none()
            && purpose == Purpose::Recover
            && matches!(
                self.status.as_str(),
                "created" | "exited" | "dead" | "removing"
            );
        let staged = endpoint.id.as_deref().unwrap_or_default().is_empty()
            && matches!(purpose, Purpose::Read | Purpose::Recover)
            && network.is_some()
            && self.status == "created";
        if staged {
            require(!member)?;
            if endpoint.aliases.as_ref().is_none_or(Vec::is_empty) {
                return Ok(());
            }
        } else if missing {
            require(endpoint.id.as_deref().unwrap_or_default().is_empty())?;
            if endpoint.aliases.is_none() {
                return Ok(());
            }
        } else {
            require(endpoint.id.as_ref() == Some(&network.ok_or(Error::Ownership)?.id))?;
        }
        self.check_aliases(endpoint, aliases)?;
        require(
            member
                || network.is_some_and(|n| n.waiting.contains(&self.id))
                || !matches!(self.status.as_str(), "running" | "paused" | "restarting"),
        )
    }
    fn check_aliases(&self, endpoint: &Endpoint, aliases: &[String]) -> Result<()> {
        let mut expected = vec![self.name.clone()];
        if !self.oneoff {
            expected.push(self.service.clone());
            expected.extend_from_slice(aliases);
            expected.sort();
            expected.dedup();
        }
        require(endpoint.aliases.as_ref() == Some(&expected))
    }
}

struct Network {
    id: String,
    members: BTreeSet<String>,
    waiting: BTreeSet<String>,
    placeholders: BTreeSet<String>,
}

pub(super) struct Observation {
    pub containers: Vec<Container>,
    pub volumes: BTreeMap<String, String>,
    networks: BTreeMap<String, Network>,
}

pub(super) enum Inspection {
    Settled(Observation),
    Restarting,
    Transient,
}

impl Inspection {
    pub(super) fn settled(self) -> Result<Observation> {
        match self {
            Self::Settled(state) => Ok(state),
            _ => Err(Error::Ownership),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Purpose {
    Read,
    Strict,
    Stop,
    Recover,
}

impl Observation {
    pub fn empty(&self) -> bool {
        self.containers.is_empty() && self.networks.is_empty()
    }
}

impl Scan<'_> {
    fn containers(&mut self, listed: &Index) -> Result<Vec<Container>> {
        self.inspect(Kind::Container, listed)?
            .into_iter()
            .map(|row| Container::read(self.engine.generation, row))
            .collect()
    }

    fn volumes(&mut self, listed: &Index) -> Result<BTreeMap<String, String>> {
        let mut times = BTreeMap::new();
        for row in self.inspect(Kind::Volume, listed)? {
            let name = field(&row, "name")?;
            let created = field(&row, "createdAt")?;
            require(
                row.as_object().is_some_and(|fields| fields.len() == 8)
                    && self.engine.generation.volumes.matches(
                        name,
                        field(&row, "storage")?,
                        created,
                    ),
            )?;
            times.insert(name.to_owned(), created.to_owned());
        }
        Ok(times)
    }

    fn topology(
        &mut self,
        containers: Vec<Container>,
        networks: &Index,
        volumes: BTreeMap<String, String>,
        purpose: Purpose,
        retrying: &BTreeSet<String>,
    ) -> Result<Observation> {
        let g = self.engine.generation;
        let policies = policies(g, purpose == Purpose::Recover)?;
        let mut observed = BTreeMap::new();
        for row in self.inspect(Kind::Network, networks)? {
            let name = field(&row, "name")?;
            require(
                row.as_object().is_some_and(|o| o.len() == 9)
                    && row["driver"] == "bridge"
                    && row["internal"]
                        .as_bool()
                        .is_some_and(|v| policies.get(name) == Some(&v)),
            )?;
            let net = Network::observe(&row, &containers, &g.name, retrying)?;
            require(observed.insert(name.to_owned(), net).is_none())?;
        }
        for c in &containers {
            c.check(g, &observed, purpose)?;
        }
        Ok(Observation {
            containers,
            networks: observed,
            volumes,
        })
    }
}

fn endpoints(o: &Observation) -> BTreeMap<&str, (&str, bool, bool, &Endpoints)> {
    o.containers
        .iter()
        .map(|c| {
            (
                c.id.as_str(),
                (c.service.as_str(), c.oneoff, c.previous, &c.endpoints),
            )
        })
        .collect()
}

pub(super) fn read(engine: &Engine, purpose: Purpose, deadline: Instant) -> Result<Observation> {
    read_pair(engine, purpose, deadline, &BTreeSet::new(), None)?.settled()
}

// Only startup polling may supply retrying services. A gap in either scan
// discards the whole pair. No partial topology can authorize an effect.
pub(super) fn read_pair(
    engine: &Engine,
    purpose: Purpose,
    deadline: Instant,
    retrying: &BTreeSet<String>,
    readiness: Option<readiness::Read>,
) -> Result<Inspection> {
    let mut scan = Scan::new(
        engine,
        deadline.min(Instant::now() + Duration::from_secs(60)),
    );
    scan.readiness = readiness;
    let containers = scan.list(Kind::Container)?;
    let first = scan.containers(&containers)?;
    // A volume can be replaced under its original name. Compare both
    // inspections to the saved policy and to each other before reading logs.
    let policy = &engine.generation.volumes;
    let volumes = scan.list(Kind::Volume)?;
    if purpose != Purpose::Read {
        if policy.names().next().is_none() {
            require(volumes.is_empty())?;
        } else {
            require(matches!(purpose, Purpose::Stop | Purpose::Recover) && !policy.pending)?;
        }
    }
    let stored = scan.volumes(&volumes)?;
    let networks = scan.list(Kind::Network)?;
    let first = scan.topology(first, &networks, stored, purpose, retrying)?;
    require(policy.complete(&first.volumes))?;
    let second = scan.containers(&containers)?;
    let verified = scan.volumes(&volumes)?;
    let second = scan.topology(second, &networks, verified, purpose, retrying)?;
    require(endpoints(&first) == endpoints(&second) && first.volumes == second.volumes)?;
    require(
        containers == scan.list(Kind::Container)?
            && volumes == scan.list(Kind::Volume)?
            && networks == scan.list(Kind::Network)?,
    )?;
    first.confirm(second)
}
