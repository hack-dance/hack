//! A helper lock serializes probe, adoption, gated launch and last release.
//! No response can authorize a stop. Only an owned claim with a matching
//! process birth and a still-held lock can do so.
use super::{
    Failure, Id, LOCK, Result, STATE, Spec, active,
    census::{self, Stopped},
    launch::Gate,
    name_valid, probe, saved_dir,
    store::{Locked, Slot},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    io,
    net::{Ipv4Addr, TcpListener},
    path::Path,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Starting,
    Ready,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "ownership", rename_all = "lowercase")]
enum Ownership {
    Adopted,
    Owned {
        pid: i32,
        birth: String,
        phase: Phase,
    },
}

#[derive(Serialize, Deserialize)]
struct Claim {
    version: u8,
    helper: String,
    port: u16,
    holders: Vec<String>,
    #[serde(flatten)]
    ownership: Ownership,
}

impl Claim {
    fn read(slot: &Slot, id: &Id) -> Result<Option<Self>> {
        let Some(data) = slot.text()? else {
            return Ok(None);
        };
        let original =
            hack_config_compiler::read_document(data.as_bytes()).map_err(|_| Failure::Claim)?;
        let value: Self = serde_json::from_str(data).map_err(|_| Failure::Claim)?;
        // Flattened ownership has different exact fields in the two cases.
        // Reject extra fields even on the unit (adopted) variant.
        let mut entries = BTreeSet::new();
        if value.version != 1
            || value.helper != id.name
            || value.port != id.port
            || value.holders.len() > 256
            || value
                .holders
                .iter()
                .any(|s| !name_valid(s) || !entries.insert(s))
            || matches!(&value.ownership,Ownership::Owned{pid,birth,..} if *pid<=1 || birth.is_empty() || birth.len()>64)
            || serde_json::to_value(&value).map_err(|_| STATE)? != original
        {
            return Err(Failure::Claim);
        }
        Ok(Some(value))
    }
    fn owner(&self) -> Option<census::Identity> {
        match &self.ownership {
            Ownership::Adopted => None,
            Ownership::Owned { pid, birth, .. } => Some(census::Identity {
                pid: *pid,
                birth: birth.clone(),
            }),
        }
    }
    fn owned(&mut self, id: &census::Identity, phase: Phase) {
        self.ownership = Ownership::Owned {
            pid: id.pid,
            birth: id.birth.clone(),
            phase,
        };
    }
}

impl Id {
    fn with_claim<T>(
        &self,
        home: &Path,
        signal: &AtomicUsize,
        timeout: Duration,
        run: impl FnOnce(&mut Slot, Option<Claim>) -> Result<T>,
    ) -> Result<T> {
        let dir = saved_dir(home, &format!("{}-{}", self.name, self.port))?;
        Locked::run(&dir, &self.name, timeout, signal, |held| {
            let mut slot = held
                .read(&format!("{}.claim.json", self.name), 8192)
                .map_err(|_| Failure::Claim)?;
            let prior = Claim::read(&slot, self)?;
            run(&mut slot, prior)
        })
    }
    pub(super) fn release(
        &self,
        home: &Path,
        holder: &str,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<&'static str> {
        self.with_claim(home, &AtomicUsize::new(0), LOCK, |slot, prior| {
            let Some(mut claim) = prior else {
                return Ok(": no claim to release.");
            };
            check()?;
            let before = claim.holders.len();
            claim.holders.retain(|s| s != holder);
            if !claim.holders.is_empty() {
                if before != claim.holders.len() {
                    slot.json(&claim)?;
                }
                return Ok(" left running for its other holders.");
            }
            let Some(owner) = claim.owner() else {
                slot.clear()?;
                return Ok(" released; it was adopted, so Hack left it running.");
            };
            let message = match owner.stop(Duration::from_secs(2), &|| {
                slot.valid()?;
                check()
            })? {
                Stopped::Confirmed => " stopped.",
                Stopped::Absent => ": stale claim cleared; nothing was signalled.",
                Stopped::Unconfirmed => {
                    check()?;
                    slot.json(&claim)?;
                    return Err(Failure::Unconfirmed);
                }
            };
            check()?;
            slot.clear()?;
            Ok(message)
        })
    }
}

pub(super) struct Started {
    pub how: &'static str,
    pub added: bool,
}

struct Attempt<'a> {
    spec: &'a Spec,
    deadline: Instant,
    signal: &'a AtomicUsize,
}

impl Spec {
    pub(super) fn ensure(
        &self,
        home: &Path,
        holder: &str,
        signal: &AtomicUsize,
    ) -> Result<Started> {
        let attempt = Attempt {
            spec: self,
            deadline: Instant::now() + self.timeout,
            signal,
        };
        self.id
            .with_claim(home, signal, self.timeout, |slot, prior| {
                let mut claim = prior.unwrap_or_else(|| Claim {
                    version: 1,
                    helper: self.id.name.clone(),
                    port: self.id.port,
                    ownership: Ownership::Adopted,
                    holders: vec![],
                });
                let added = !claim.holders.iter().any(|s| s == holder);
                if added {
                    if claim.holders.len() >= 256 {
                        return Err(Failure::Claim);
                    }
                    claim.holders.push(holder.to_owned());
                }
                let how = attempt.run(slot, &mut claim)?;
                Ok(Started { how, added })
            })
    }
}

impl Attempt<'_> {
    fn check(&self, slot: &Slot) -> Result<()> {
        active(self.signal, self.deadline)?;
        slot.valid()
    }
    fn run(&self, slot: &mut Slot, claim: &mut Claim) -> Result<&'static str> {
        self.check(slot)?;
        let owner = claim.owner();
        if let Some(id) = &owner
            && id.live(self.signal)?
        {
            let starting = matches!(
                claim.ownership,
                Ownership::Owned {
                    phase: Phase::Starting,
                    ..
                }
            );
            let result = self.ready(slot, claim, id);
            if starting
                && matches!(
                    result,
                    Err(Failure::Exited | Failure::Deadline | Failure::Foreign | Failure::Upstream)
                )
            {
                stop_failed(slot, id);
            }
            result?;
            return Ok("reused");
        }
        match probe::observe(self.spec, self.deadline, self.signal)? {
            probe::Identity::Match(pid) => {
                if owner
                    .as_ref()
                    .is_some_and(|id| pid == Some(i64::from(id.pid)))
                {
                    return Err(Failure::Claim);
                }
                self.check(slot)?;
                claim.ownership = Ownership::Adopted;
                slot.json(claim)?;
                return Ok("adopted (identity verified; Hack will not stop it)");
            }
            probe::Identity::Unknown => return Err(Failure::Foreign),
            probe::Identity::NoAnswer => (),
        }
        let port = self.spec.id.port;
        if let Err(e) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
            return Err(if e.kind() == io::ErrorKind::AddrInUse {
                Failure::Foreign
            } else {
                Failure::Port
            });
        }
        self.check(slot)?;
        let mut gate = Gate::spawn(self.spec)?;
        let id = gate.identify(self.signal)?;
        claim.owned(&id, Phase::Starting);
        self.check(slot)?;
        slot.json(claim)?;
        let result = self
            .check(slot)
            .and_then(|()| gate.open())
            .and_then(|()| self.ready(slot, claim, &id));
        if let Err(error) = result {
            drop(gate);
            stop_failed(slot, &id);
            return Err(error);
        }
        Ok("started")
    }
    fn ready(&self, slot: &mut Slot, claim: &mut Claim, owner: &census::Identity) -> Result<()> {
        let mut delay = Duration::from_millis(100);
        loop {
            self.check(slot)?;
            if !owner.live(self.signal)? {
                return Err(Failure::Exited);
            }
            if let probe::Identity::Match(pid) =
                probe::observe(self.spec, self.deadline, self.signal)?
            {
                if pid.is_some_and(|p| p != i64::from(owner.pid)) {
                    return Err(Failure::Foreign);
                }
                if !owner.live(self.signal)? {
                    return Err(Failure::Exited);
                }
                self.check(slot)?;
                claim.owned(owner, Phase::Ready);
                return slot.json(claim);
            }
            let next = (Instant::now() + delay).min(self.deadline);
            while Instant::now() < next {
                active(self.signal, self.deadline)?;
                std::thread::sleep(
                    next.saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(25)),
                );
            }
            delay = (delay * 2).min(Duration::from_secs(2));
        }
    }
}

fn stop_failed(slot: &mut Slot, owner: &census::Identity) {
    if matches!(
        owner.stop(Duration::from_secs(1), &|| slot.valid()),
        Ok(Stopped::Absent | Stopped::Confirmed)
    ) {
        let _ = slot.clear();
    }
}
