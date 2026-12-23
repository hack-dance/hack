//! The authored owner records the lease *before* sending an acquire.
//! The runtime and DNS owner are independently verified before Ready.
//! No failed operation transfers to another frontend after admission.
mod direct;
use super::{
    Pin, Setting,
    active::Active,
    random_id, setting,
    storage::{self, Store},
    wire,
};
use crate::{
    native::RuntimeFile,
    process::{exit_ready, session},
    saved::Admission,
};
pub(crate) use direct::{ACQUIRE, DirectRoutes};
use hack_runtime_core::{
    Candidate,
    project::native::RouteIntent,
    provider::{
        graph::native::Receipt,
        shared_https::{Binary, Binding, Lease, LeaseRequest, OWNER_ARGUMENT, Pool, Runtime},
    },
};
use sha2::{Digest, Sha256};
use std::{
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Selected {
    root: PathBuf,
    name: String,
    pin: Pin,
    caddy: RuntimeFile,
    cli: RuntimeFile,
    frontend: Binary,
    runtime: RuntimeFile,
    runtime_sha256: String,
}
impl Selected {
    fn prepare(root: &Path, name: &str, candidate: &Candidate) -> Option<Self> {
        let Setting::Configured(pin) =
            setting(root, Some(name), || Some(candidate.checkout.clone()))?
        else {
            return None;
        };
        let (caddy, hash) = RuntimeFile::executable(&pin.binary, true)?;
        if hash != pin.digest {
            return None;
        }
        let binary = std::env::current_exe().ok()?.canonicalize().ok()?;
        let (cli, sha256) = RuntimeFile::executable(&binary, false)?;
        let frontend = Binary { binary, sha256 };
        let (runtime, runtime_sha256) = RuntimeFile::executable(&candidate.executable, false)?;

        let selected = Self {
            root: root.into(),
            name: name.into(),
            pin,
            caddy,
            cli,
            frontend,
            runtime,
            runtime_sha256,
        };
        selected.check(candidate)?;
        Some(selected)
    }
    pub(crate) fn check(&self, candidate: &Candidate) -> Option<()> {
        let Setting::Configured(active) = setting(&self.root, Some(&self.name), || {
            Some(candidate.checkout.clone())
        })?
        else {
            return None;
        };
        if active != self.pin {
            return None;
        }
        self.cli.check(&self.frontend.binary)?;
        self.caddy.check(&self.pin.binary)?;
        self.runtime.check(&candidate.executable)
    }

    fn binding(&self, candidate: &Candidate, pool: Pool) -> Option<Binding> {
        self.check(candidate)?;
        Some(Binding {
            runtime: Runtime {
                home: candidate.checkout.clone(),
                binary: candidate.executable.clone(),
            },
            runtime_sha256: self.runtime_sha256.clone(),
            frontend: self.frontend.clone(),
            pool,
            caddy_binary: self.pin.binary.clone(),
            caddy_sha256: self.pin.digest.clone(),
            https_port: self.pin.port,
            certificate_name_limit: 256,
        })
    }

    fn spawn(&self, path: &Path, candidate: &Candidate) -> Option<Child> {
        self.check(candidate)?;
        let mut command = Command::new(&self.frontend.binary);
        command
            .args([Path::new(OWNER_ARGUMENT), path])
            .current_dir(&candidate.checkout)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &candidate.checkout)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        session(&mut command);
        command.spawn().ok()
    }
}

pub(crate) struct Publication {
    selected: Selected,
    route: RouteIntent,
    pub address: String,
    pub identity: [u8; 32],
}
impl Publication {
    pub(crate) fn prepare(
        root: &Path,
        name: &str,
        route: &RouteIntent,
        preferred: &str,
        candidate: &Candidate,
    ) -> Option<Self> {
        let selected = Selected::prepare(root, name, candidate)?;
        let address =
            crate::authored::address::url(&route.routing, selected.pin.port, Some(preferred))?;
        let identity = Sha256::digest(
            serde_json::to_vec(&(
                &selected.pin,
                &selected.frontend,
                &selected.runtime_sha256,
                route,
                &address,
            ))
            .ok()?,
        )
        .into();
        Some(Self {
            selected,
            route: route.clone(),
            address,
            identity,
        })
    }
    pub(crate) fn check(&self, candidate: &Candidate) -> Option<()> {
        self.selected.check(candidate)
    }
    fn binding(&self, candidate: &Candidate, receipt: &Receipt) -> Option<Binding> {
        let mut routed = receipt
            .resources()
            .values()
            .filter_map(|r| Some((&r.key, r.routing.as_ref()?)));
        let (service, route) = routed.next()?;
        if service != &self.route.service || route != &self.route.routing || routed.next().is_some()
        {
            return None;
        }

        self.selected.binding(
            candidate,
            Pool {
                kind: Default::default(),
                owner: receipt.owner().into(),
                boot_id: receipt.boot().into(),
            },
        )
    }
}

struct Target<'a> {
    selected: &'a Selected,
    candidate: &'a Candidate,
    binding: Binding,
    request: LeaseRequest,
    hosts: &'a [String],
}

#[derive(Default)]
pub(crate) struct RouteLease {
    pending: Option<(Store, Lease)>,
    held: Option<UnixStream>,
    child: Option<Child>,
}

impl RouteLease {
    fn connect(
        &self,
        store: &Store,
        until: Instant,
        active: impl Fn() -> bool,
    ) -> Option<UnixStream> {
        let deadline = until.min(Instant::now() + Duration::from_secs(55));
        while Instant::now() < deadline && active() {
            if let Some(child) = &self.child
                && exit_ready(child).ok()?
            {
                return None;
            }
            if let Some((endpoint, file)) = store.endpoint()? {
                let conn = wire::connect(&endpoint.socket, deadline)?;
                file.unchanged()?;
                store.check()?;
                if storage::socket(&endpoint.socket)? != (endpoint.dev, endpoint.ino) {
                    return None;
                }
                return Some(conn);
            }
            thread::sleep(Duration::from_millis(25));
        }
        None
    }

    pub(crate) fn acquire(
        &mut self,
        publication: &Publication,
        candidate: &Candidate,
        receipt: &Receipt,
        admission: &mut Admission,
        until: Instant,
        active: impl Fn() -> bool,
    ) -> Option<()> {
        let binding = publication.binding(candidate, receipt)?;
        let request = LeaseRequest {
            run: receipt.ready_run(admission.namespace()).ok()?.into(),
            attempt: random_id()?,
            namespace: admission.namespace().into(),
            plan_id: receipt.review().review_id().into(),
        };
        self.claim(
            Target {
                selected: &publication.selected,
                candidate,
                binding,
                request,
                hosts: &publication.route.routing.hostnames,
            },
            until,
            active,
            |lease| {
                if let Some(lease) = lease {
                    admission.record_https(lease)?;
                }
                admission.check()
            },
        )
    }
    fn claim(
        &mut self,
        target: Target<'_>,
        until: Instant,
        active: impl Fn() -> bool,
        mut check: impl FnMut(Option<&Lease>) -> Option<()>,
    ) -> Option<()> {
        let Target {
            selected,
            candidate,
            binding,
            request,
            hosts,
        } = target;
        if self.pending.is_some() {
            return None;
        }
        let store = Store::ensure(binding.clone(), until, &active, |path| {
            self.child = Some(selected.spawn(path, candidate)?);
            Some(())
        })?;
        let identity = store.config.identify(&request)?;
        // The branch-scoped intent survives a disconnect, a killed worker
        // and a lost reply. Recovery never has to invent a lease ID.
        check(Some(&identity))?;
        self.pending = Some((store, identity));
        let (store, expected) = self.pending.as_ref()?;
        let mut peer = self.connect(store, until, &active)?;
        selected.check(candidate)?;
        check(None)?;
        if !active() {
            return None;
        }
        wire::send(
            &mut peer,
            &wire::Request::Acquire {
                version: 1,
                owner_generation: store.config.owner_generation.clone(),
                lease: request,
            },
            until,
        )?;
        let answer: wire::Acquired = wire::receive(&mut peer, until, &active)?;
        if !answer.ok || answer.version != 1 || answer.identity != *expected {
            return None;
        }
        self.held = Some(peer);
        let live = || active() && !self.lost();
        let frontend = Active::read(&binding, until)?;
        verify_hosts(&frontend, &binding, hosts, until, live)?;
        live().then_some(())?;
        check(None)?;
        selected.check(candidate)
    }
    pub(crate) fn lost(&self) -> bool {
        self.pending.is_some() && self.held.as_ref().is_none_or(|stream| !wire::quiet(stream))
    }

    pub(crate) fn release(&mut self, recorded: &Lease) -> Option<()> {
        let (store, identity) = self.pending.as_ref()?;
        if identity != recorded {
            return None;
        }
        let until = Instant::now() + Duration::from_secs(60);
        let mut peer = match self.held.take() {
            Some(peer) if wire::quiet(&peer) => peer,
            _ => self.connect(store, until, || true)?,
        };
        store.check()?;
        wire::send(
            &mut peer,
            &wire::Request::Release {
                version: 1,
                identity: identity.clone(),
            },
            until,
        )?;
        let reply: wire::Released = wire::receive(&mut peer, until, || true)?;
        if !reply.ok || reply.version != 1 || reply.released != identity.lease_id {
            return None;
        }
        store.confirmed(identity)?;
        self.pending = None;
        Some(())
    }
}
impl Drop for RouteLease {
    fn drop(&mut self) {
        // Another project can outlive the project that started the owner.
        // Never signal the shared process or wait for another project's lease.
        if let Some(child) = &mut self.child {
            let _ = child.try_wait();
        }
    }
}

fn verify_hosts(
    frontend: &Active,
    binding: &Binding,
    hosts: &[String],
    until: Instant,
    live: impl Fn() -> bool + Copy,
) -> Option<()> {
    for host in hosts {
        let deadline = until.min(Instant::now() + Duration::from_secs(30));
        loop {
            if Instant::now() >= deadline || !live() {
                return None;
            }
            let attempt = deadline.min(Instant::now() + Duration::from_secs(5));
            if frontend
                .ask(binding, host, attempt, live)
                .is_some_and(|answer| answer.serving())
            {
                break;
            }
            thread::sleep(
                deadline
                    .checked_duration_since(Instant::now())?
                    .min(Duration::from_millis(250)),
            );
        }
    }

    Some(())
}
