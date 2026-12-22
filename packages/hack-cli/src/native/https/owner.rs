//! One serial authority per runtime home. An abandoned socket strands its
//! receipt for recovery, never frees a route. Verification precedes every
//! mutation. The last successful release retires the exact generation.
use super::{
    frontend::{Binaries, Frontend, scratch},
    graph,
    socket::Published,
    storage::{CONFIG, ENDPOINT, LIMIT, Store},
    wire::{self, Request},
};
use crate::{
    inputs::absent,
    process::{QuitSignals, interrupted_exit},
    saved::{Directory, Record},
};
use hack_runtime_core::provider::shared_https::{Binding, Endpoint, Lease};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::Path,
    sync::{Arc, atomic::AtomicUsize},
    time::{Duration, Instant},
};

trait Backend {
    fn check(&self) -> Option<()>;
    fn verify(&self, operation: Option<(&Lease, bool)>) -> Option<()>;
    fn close(&mut self) -> Option<()>;
}
struct Live<'a> {
    binding: &'a Binding,
    frontend: Frontend,
    signal: Arc<AtomicUsize>,
}
impl Backend for Live<'_> {
    fn check(&self) -> Option<()> {
        if interrupted_exit(&self.signal).is_some() {
            return None;
        }
        self.frontend.check()
    }
    fn verify(&self, operation: Option<(&Lease, bool)>) -> Option<()> {
        graph::verify(self.binding, operation, &self.signal)
    }
    fn close(&mut self) -> Option<()> {
        self.frontend.close()
    }
}

struct Control {
    dir: Directory,
    socket: Published,
    endpoint: Record,
}
impl Control {
    fn publish(store: &Store, stage: &mut &'static str) -> Option<Self> {
        let dir = scratch("hk-https-leases-")?;
        let result = (|| {
            let socket = Published::bind(&dir, "control.sock")?;
            *stage = "control-verification";
            let value = Endpoint {
                version: 1,
                owner_generation: store.config.owner_generation.clone(),
                socket: socket.path.clone(),
                dev: socket.id.0,
                ino: socket.id.1,
            };
            value
                .matches(&store.config.owner_generation)
                .then_some(())?;
            socket.check()?;
            store.check()?;
            *stage = "endpoint-publication";
            let endpoint = store.root.publish_json(ENDPOINT, &value, LIMIT)?;
            Some((socket, endpoint))
        })();
        if result.is_none() && dir.check().is_some() {
            let _ = fs::remove_dir(dir.path());
        }
        let (socket, endpoint) = result?;
        Some(Self {
            dir,
            socket,
            endpoint,
        })
    }
    fn check(&self) -> Option<()> {
        self.dir.check()?;
        self.socket.check()?;
        self.endpoint.unchanged()
    }
}
impl Drop for Control {
    fn drop(&mut self) {
        if self.socket.retire().is_some() && self.dir.check().is_some() {
            let _ = fs::remove_dir(self.dir.path());
        }
    }
}

struct Entry {
    identity: Lease,
    file: Record,
}
struct Peer {
    stream: UnixStream,
    lease: Option<String>,
    until: Instant,
}
struct Server<'a, B> {
    store: &'a Store,
    backend: B,
    control: Control,
    leases: BTreeMap<String, Entry>,
    peers: Vec<Peer>,
    closing: bool,
}
impl<B: Backend> Server<'_, B> {
    fn check(&self) -> Option<()> {
        self.backend.check()?;
        self.control.check()?;
        self.store.check()
    }
    fn acquire(&mut self, lease: Lease) -> Option<()> {
        if self.closing || self.leases.values().any(|e| e.identity.run == lease.run) {
            return None;
        }
        self.backend.verify(Some((&lease, true)))?;
        self.check()?;
        let file = self.store.admit(&lease)?;
        self.leases.insert(
            lease.lease_id.clone(),
            Entry {
                identity: lease,
                file,
            },
        );
        self.check()
    }

    /// A release can also reconcile an acquisition that never answered.
    /// Even that case must prove the exact attempt and fresh graph removal.
    fn release(&mut self, lease: &Lease, stage: &mut &'static str) -> Option<()> {
        *stage = "lease-validation";
        if self.closing || !self.store.config.owns(lease) {
            return None;
        }
        let id = &lease.lease_id;
        let entry = self.leases.get(id);
        let exact = || {
            if let Some(entry) = entry {
                if entry.identity != *lease {
                    return None;
                }
                entry.file.unchanged()?;
            } else if !absent(&self.store.leases.path().join(Store::record_name(lease))) {
                return None;
            }
            Some(())
        };
        exact()?;
        *stage = "graph-verification";
        self.backend.verify(Some((lease, false)))?;
        self.check()?;
        exact()?;
        let last = self.leases.len() == usize::from(entry.is_some());
        if last {
            *stage = "idle-verification";
            self.backend.verify(None)?;
            self.check()?;
            exact()?;
            *stage = "frontend-close";
            self.closing = true;
            self.backend.close()?;
            self.control.check()?;
        }
        *stage = "release-publication";
        self.store.release(lease, last)?;
        if let Some(entry) = entry {
            entry.file.retire(&self.store.leases)?;
        }
        self.leases.remove(id);
        if last {
            *stage = "owner-retirement";
            self.store.retire(&self.control.endpoint)?;
        }
        Some(())
    }

    fn handle(&mut self, mut peer: Peer) -> Option<()> {
        let until = Instant::now() + Duration::from_secs(2);
        let req = wire::receive(
            &mut peer.stream,
            if peer.lease.is_some() {
                until
            } else {
                until.min(peer.until)
            },
            || self.backend.check().is_some(),
        );
        let Some(req) = req else {
            return Some(());
        };
        self.check()?;
        match req {
            Request::Acquire {
                version: 1,
                owner_generation,
                lease,
            } if peer.lease.is_none() && owner_generation == self.store.config.owner_generation => {
                if let Some(identity) = self.store.config.identify(&lease)
                    && self.acquire(identity.clone()).is_some()
                {
                    peer.lease = Some(identity.lease_id.clone());
                    let reply = wire::Acquired {
                        version: 1,
                        ok: true,
                        identity,
                    };
                    if wire::send(
                        &mut peer.stream,
                        &reply,
                        Instant::now() + Duration::from_secs(1),
                    )
                    .is_some()
                    {
                        self.peers.push(peer);
                    }
                }
            }
            Request::Release {
                version: 1,
                identity,
            } if identity.valid()
                && peer
                    .lease
                    .as_ref()
                    .is_none_or(|id| id == &identity.lease_id) =>
            {
                let mut stage = "owner-validation";
                let success = self.release(&identity, &mut stage).is_some();
                let until = Instant::now() + Duration::from_secs(1);
                if success {
                    self.peers
                        .retain(|p| p.lease.as_ref() != Some(&identity.lease_id));
                    let reply = wire::Released {
                        version: 1,
                        ok: true,
                        released: identity.lease_id,
                    };
                    let _ = wire::send(&mut peer.stream, &reply, until);
                } else {
                    let failure = serde_json::json!({"version":1,"ok":false,"operation":"release","identity":identity,"stage":stage,"nativeCode":null});
                    let _ = wire::send(&mut peer.stream, &failure, until);
                    if self.closing {
                        return None;
                    }
                }
            }
            _ => (),
        }
        Some(())
    }

    fn serve(mut self) -> Option<()> {
        let mut startup = Some(Instant::now() + Duration::from_secs(30));
        let mut next_boot = Instant::now();
        while !self.closing {
            self.check()?;
            let now = Instant::now();
            if now >= next_boot {
                if graph::ended(&self.store.config.binding) {
                    return None;
                }
                next_boot = now + Duration::from_secs(5);
            }
            if startup.is_some_and(|start| now >= start) {
                startup = None;
                if self.leases.is_empty() && self.backend.verify(None).is_some() {
                    self.check()?;
                    self.backend.close()?;
                    self.control.check()?;
                    return self.store.retire(&self.control.endpoint);
                }
            }
            self.peers.retain(|p| p.lease.is_some() || p.until > now);
            let listener = &self.control.socket.listener;
            let mut fds = std::iter::once(listener.as_raw_fd())
                .chain(self.peers.iter().map(|p| p.stream.as_raw_fd()))
                .map(|fd| libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect::<Vec<_>>();
            // Service one peer and rebuild the poll set. A release can
            // remove another connection, invalidating earlier indices.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len().try_into().ok()?, 500) };
            if ready < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return None;
            }
            if let Some(index) = fds[1..].iter().position(|p| p.revents != 0) {
                let peer = self.peers.swap_remove(index);
                self.handle(peer)?;
            } else if fds[0].revents & libc::POLLIN != 0 {
                let (stream, _) = listener.accept().ok()?;
                if self.peers.len() < 128 {
                    stream.set_nonblocking(false).ok()?;
                    self.peers.push(Peer {
                        stream,
                        lease: None,
                        until: Instant::now() + Duration::from_secs(2),
                    });
                }
            }
        }
        Some(())
    }
}

pub(crate) fn run(exe: &Path, args: &[OsString]) -> Option<()> {
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return None;
    }
    let [given] = args else {
        return None;
    };
    let path = Path::new(given);
    let home = path.parent()?.parent()?.parent()?;
    let store = Store::open(home)?;
    let binding = &store.config.binding;
    if path.as_os_str() != store.root.path().join(CONFIG).as_os_str()
        || !absent(&store.root.path().join(ENDPOINT))
        || !absent(&store.root.path().join("startup-failure.json"))
        || fs::read_dir(store.leases.path()).ok()?.next().is_some()
    {
        return None;
    }
    if crate::native::bundled(exe)?.as_os_str() != binding.runtime.binary.as_os_str() {
        return None;
    }
    let pins = Binaries::pin(binding, exe)?;
    let signal = QuitSignals::listen().ok()?;
    store.check()?;
    let mut stage = "frontend-start";
    let mut uncertain = false;
    let Some(mut frontend) =
        Frontend::start(&store, &pins, &signal.status, &mut stage, &mut uncertain)
    else {
        let _ = store.mark_failure(stage, uncertain);
        return None;
    };
    stage = "control-publication";
    let Some(control) = Control::publish(&store, &mut stage) else {
        let _ = store.mark_failure(stage, frontend.close().is_none());
        return None;
    };
    let backend = Live {
        binding,
        frontend,
        signal: signal.status.clone(),
    };
    Server {
        store: &store,
        backend,
        control,
        leases: BTreeMap::new(),
        peers: Vec::new(),
        closing: false,
    }
    .serve()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hack_runtime_core::provider::shared_https::{Binary, LeaseRequest, Pool, Runtime};
    use std::{sync::atomic::Ordering, thread};
    struct Checks(Arc<AtomicUsize>);
    impl Backend for Checks {
        fn check(&self) -> Option<()> {
            Some(())
        }
        fn verify(&self, op: Option<(&Lease, bool)>) -> Option<()> {
            match op {
                Some((_, true)) => Some(()),
                Some((_, false)) => (self.0.load(Ordering::Acquire) >= 1).then_some(()),
                None => (self.0.load(Ordering::Acquire) >= 2).then_some(()),
            }
        }
        fn close(&mut self) -> Option<()> {
            self.0.store(3, Ordering::Release);
            Some(())
        }
    }

    fn acquire(path: &Path, expected: &Lease) -> UnixStream {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut conn = wire::connect(path, deadline).unwrap();
        wire::send(
            &mut conn,
            &Request::Acquire {
                version: 1,
                owner_generation: expected.owner_generation.clone(),
                lease: expected.request(),
            },
            deadline,
        )
        .unwrap();
        let answer: wire::Acquired = wire::receive(&mut conn, deadline, || true).unwrap();
        assert!(answer.ok && answer.version == 1 && answer.identity == *expected);
        conn
    }
    fn release(mut conn: UnixStream, identity: &Lease) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(3);
        wire::send(
            &mut conn,
            &Request::Release {
                version: 1,
                identity: identity.clone(),
            },
            deadline,
        )
        .unwrap();
        wire::receive(&mut conn, deadline, || true).unwrap()
    }
    #[test]
    fn disconnect_is_not_release_and_final_cleanup_requires_idle_proof() {
        let home = scratch("hk-https-test-").unwrap();
        let b = Binding {
            runtime: Runtime {
                home: home.path().into(),
                binary: "/runtime".into(),
            },
            frontend: Binary {
                binary: "/frontend".into(),
                sha256: "1".repeat(64),
            },
            runtime_sha256: "2".repeat(64),
            pool: Pool {
                kind: Default::default(),
                owner: "3".repeat(32),
                boot_id: "11111111-2222-3333-4444-555555555555".into(),
            },
            caddy_binary: "/caddy".into(),
            caddy_sha256: "4".repeat(64),
            https_port: 18443,
            certificate_name_limit: 256,
        };
        let store = Store::ensure(
            b,
            Instant::now() + Duration::from_secs(3),
            || true,
            |_| Some(()),
        )
        .unwrap();
        let control = Control::publish(&store, &mut "control-publication").unwrap();
        let path = control.socket.path.clone();
        let proof = Arc::new(AtomicUsize::new(0));
        let backend = Checks(proof.clone());
        let identity = |run: &str| {
            store
                .config
                .identify(&LeaseRequest {
                    run: run.repeat(32),
                    attempt: "e".repeat(32),
                    namespace: "f".repeat(64),
                    plan_id: "0".repeat(64),
                })
                .unwrap()
        };
        let a = identity("a");
        let b = identity("b");
        let saved = store.leases.path().join(Store::record_name(&a));
        let releases = store
            .storage
            .path()
            .join("released-leases")
            .join(&a.owner_generation);
        let server = thread::spawn(move || {
            Server {
                store: &store,
                control,
                backend,
                leases: BTreeMap::new(),
                peers: Vec::new(),
                closing: false,
            }
            .serve()
        });
        let dial = || wire::connect(&path, Instant::now() + Duration::from_secs(3)).unwrap();
        drop(acquire(&path, &a));
        let second = acquire(&path, &b);
        assert!(saved.is_file());
        assert_eq!(release(dial(), &a)["stage"], "graph-verification");
        assert!(saved.is_file());
        proof.store(1, Ordering::Release);
        assert_eq!(release(dial(), &a)["released"], a.lease_id);
        assert!(absent(&saved));
        assert!(wire::quiet(&second));
        assert_eq!(release(second, &b)["stage"], "idle-verification");
        assert!(!releases.join("owner-retired.json").exists());
        proof.store(2, Ordering::Release);
        assert_eq!(release(dial(), &b)["released"], b.lease_id);
        server.join().unwrap().unwrap();
        assert_eq!(proof.load(Ordering::Acquire), 3);
        for (lease, last) in [(&a, false), (&b, true)] {
            let value: serde_json::Value = serde_json::from_slice(
                &fs::read(releases.join(Store::record_name(lease))).unwrap(),
            )
            .unwrap();
            assert_eq!(value["finalOwner"], last);
            assert_eq!(value["identity"], serde_json::to_value(lease).unwrap());
        }
        assert!(releases.join("owner-retired.json").is_file());
        assert!(absent(&path) && absent(&home.path().join("native-https/shared-owner")));
        home.check().unwrap();
        fs::remove_dir_all(home.path()).unwrap();
    }
}
