//! The Direct VM group belongs to a native home and host boot. Every
//! project gets a separate lease, tied to its exact mapped run and plan.
//! Only the process that monitors the run holds the connection.
use super::{Active, Binding, RouteLease, RuntimeFile, Selected, Target, verify_hosts};
use crate::{
    native::https::{Pin, Setting, graph, setting, storage::Store},
    saved::{Record, direct::Run},
};
use hack_runtime_core::{
    Candidate,
    project::RoutingPlan,
    provider::shared_https::{Lease, LeaseRequest},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, Instant},
};

pub(crate) const ACQUIRE: Duration = Duration::from_secs(100);

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DirectRoutes {
    name: String,
    pin: Pin,
    hosts: Vec<String>,
}

fn request(run: &Run) -> LeaseRequest {
    LeaseRequest {
        run: run.run.clone(),
        attempt: run.owner.clone(),
        namespace: run.namespace.clone(),
        plan_id: run.plan_id.clone(),
    }
}

fn lease_record(store: &Store, run: &Run) -> Option<(Lease, Record)> {
    let expected = store.config.identify(&request(run))?;
    let file = Record::read(
        &store.leases.path().join(Store::record_name(&expected)),
        8192,
    )?;
    if serde_json::from_slice::<Lease>(file.contents()).ok()? != expected {
        return None;
    }
    store.unreleased(&expected)?;
    Some((expected, file))
}

impl DirectRoutes {
    /// A VM can keep running when a frontend goes away. Only describe a
    /// route as live if this run still holds the lease on the selected port.
    pub(crate) fn observed(
        root: &Path,
        name: &str,
        candidate: &Candidate,
        run: &Run,
        port: u16,
    ) -> Option<()> {
        if run.direct.phase != crate::saved::direct::Phase::Running || run.direct.boot.is_none() {
            return None;
        }
        let store = Store::open(&candidate.checkout)?;
        let binding = &store.config.binding;
        if !binding.pool.direct()
            || binding.https_port != port
            || binding.runtime.binary.as_os_str() != candidate.executable.as_os_str()
        {
            return None;
        }
        let (lease, file) = lease_record(&store, run)?;
        let selected = Selected::prepare(root, name, candidate)?;
        let expected = selected.binding(candidate, binding.pool.clone())?;
        let owner = pin_owner(expected, binding)?;
        Active::read(binding, Instant::now() + Duration::from_secs(5))?;
        graph::direct_claims(candidate, &binding.pool, &lease)?;
        if let Some(pin) = owner {
            pin.check(&binding.frontend.binary)?;
        }
        selected.check(candidate)?;
        file.unchanged()?;
        store.unreleased(&lease)
    }

    pub(crate) fn prepare(
        root: &Path,
        home: &Path,
        name: &str,
        port: Option<u16>,
        routes: &BTreeMap<String, RoutingPlan>,
    ) -> Option<Option<Self>> {
        let pin = match (setting(root, Some(name), || Some(home.into()))?, port) {
            (Setting::Absent, None) => return Some(None),
            (Setting::Configured(pin), Some(port)) if pin.port == port => pin,
            _ => return None,
        };
        let hosts: Vec<String> = routes
            .values()
            .flat_map(|route| route.hostnames.iter().cloned())
            .collect();
        if hosts.is_empty() {
            return Some(None);
        }
        if hosts.len() > 256 || hosts.iter().collect::<BTreeSet<_>>().len() != hosts.len() {
            return None;
        }
        let (_, digest) = crate::native::RuntimeFile::executable(&pin.binary, true)?;
        if digest != pin.digest {
            return None;
        }
        Some(Some(Self {
            name: name.into(),
            pin,
            hosts,
        }))
    }

    fn select(&self, root: &Path, candidate: &Candidate) -> Option<Selected> {
        let selected = Selected::prepare(root, &self.name, candidate)?;
        (selected.pin == self.pin).then_some(selected)
    }

    pub(crate) fn acquire(
        &self,
        lease: &mut RouteLease,
        root: &Path,
        candidate: &Candidate,
        run: &Run,
        active: impl Fn() -> bool,
    ) -> Option<()> {
        let selected = self.select(root, candidate)?;
        let binding = selected.binding(candidate, graph::group(candidate)?)?;
        let target = Target {
            selected: &selected,
            candidate,
            binding,
            request: request(run),
            hosts: &self.hosts,
        };
        lease.claim(target, Instant::now() + ACQUIRE, &active, |_| {
            active().then_some(())
        })
    }

    /// A repeat up or in-place restart borrows the existing owner's lease.
    /// Check it before dispatch and verify the same listener after the request.
    pub(crate) fn resume<T>(
        &self,
        root: &Path,
        candidate: &Candidate,
        run: &Run,
        active: impl Fn() -> bool,
        start: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        let selected = self.select(root, candidate)?;
        let expected = selected.binding(candidate, graph::group(candidate)?)?;
        let store = Store::open(&candidate.checkout)?;
        let binding = &store.config.binding;
        let owner = pin_owner(expected, binding)?;
        let (lease, file) = lease_record(&store, run)?;
        let live = || {
            active()
                && file.unchanged().is_some()
                && store.unreleased(&lease).is_some()
                && owner
                    .as_ref()
                    .is_none_or(|pin| pin.check(&binding.frontend.binary).is_some())
        };
        let frontend = Active::read(binding, Instant::now() + Duration::from_secs(5))?;
        let confirm = || {
            if let Some(pin) = &owner {
                pin.check_digest(&binding.frontend.binary, &binding.frontend.sha256)?;
            }
            selected.check(candidate)?;
            graph::direct_claims(candidate, &binding.pool, &lease)?;
            live().then_some(())
        };
        confirm()?;
        let result = start()?;
        verify_hosts(
            &frontend,
            binding,
            &self.hosts,
            Instant::now() + Duration::from_secs(35),
            live,
        )?;
        confirm()?;
        Some(result)
    }
}

// The stored frontend is the executable that started this owner. A different
// installed client can use its live lease, but cannot replace it or change
// the runtime, group, Caddy, port, or certificate policy. Never execute a
// path from the receipt.
fn pin_owner(mut expected: Binding, actual: &Binding) -> Option<Option<RuntimeFile>> {
    if actual == &expected {
        return Some(None);
    }
    if !actual.pool.direct() || actual.frontend.binary == expected.frontend.binary {
        return None;
    }
    expected.frontend.clone_from(&actual.frontend);
    if &expected != actual {
        return None;
    }
    let (owner, digest) = RuntimeFile::executable(&actual.frontend.binary, false)?;
    (digest == actual.frontend.sha256).then_some(Some(owner))
}

impl RouteLease {
    /// An interrupted acquisition may have reached the owner. A complete
    /// release still requires the runtime to prove this project is idle.
    pub(crate) fn release_direct(&mut self) -> Option<()> {
        let Some((store, identity)) = &self.pending else {
            return Some(());
        };
        if !store.config.binding.pool.direct() {
            return None;
        }
        self.release(&identity.clone())
    }
}

#[test]
fn resume_pins_the_original_frontend_and_requires_the_same_direct_binding() {
    use hack_runtime_core::provider::shared_https::{Binary, Pool, PoolKind, Runtime};
    use std::{fs, os::unix::fs::PermissionsExt};
    let (_held, _, home) = crate::saved::direct::tests::fixture();
    let path = home.join("owner");
    fs::write(&path, b"original").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    let expected = Binding {
        runtime: Runtime {
            home: home.clone(),
            binary: home.join("runtime"),
        },
        runtime_sha256: "1".repeat(64),
        frontend: Binary {
            binary: home.join("client"),
            sha256: "2".repeat(64),
        },
        pool: Pool {
            kind: PoolKind::Direct,
            owner: "3".repeat(32),
            boot_id: "11111111-2222-3333-4444-555555555555".into(),
        },
        caddy_binary: home.join("caddy"),
        caddy_sha256: "4".repeat(64),
        https_port: 18443,
        certificate_name_limit: 256,
    };
    assert!(pin_owner(expected.clone(), &expected).unwrap().is_none());
    let mut live = expected.clone();
    live.frontend = Binary {
        binary: path.clone(),
        sha256: RuntimeFile::executable(&path, false).unwrap().1,
    };
    assert!(live.valid());
    let pin = pin_owner(expected.clone(), &live).unwrap().unwrap();

    let rejects = |modify: fn(&mut Binding)| {
        let mut changed = live.clone();
        modify(&mut changed);
        assert!(pin_owner(expected.clone(), &changed).is_none());
    };
    rejects(|b| b.runtime.binary.push("other"));
    rejects(|b| b.runtime_sha256 = "a".repeat(64));
    rejects(|b| b.pool.owner = "b".repeat(32));
    rejects(|b| b.pool.kind = PoolKind::default());
    rejects(|b| b.caddy_sha256 = "c".repeat(64));
    rejects(|b| b.https_port += 1);
    rejects(|b| b.certificate_name_limit += 1);
    rejects(|b| b.frontend.sha256 = "d".repeat(64));
    pin.check_digest(&path, &live.frontend.sha256).unwrap();
    assert!(pin.check_digest(&path, &"d".repeat(64)).is_none());
    fs::write(&path, b"replaced").unwrap();
    assert!(pin.check_digest(&path, &live.frontend.sha256).is_none());
    assert!(pin_owner(expected, &live).is_none());
    // A new inode with the original bytes is not the pinned executable.
    fs::rename(&path, home.join("old")).unwrap();
    fs::write(&path, b"original").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(pin.check_digest(&path, &live.frontend.sha256).is_none());
}
