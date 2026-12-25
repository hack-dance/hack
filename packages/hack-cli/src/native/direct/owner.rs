//! A detached owner observes one mapping. Its private channel binds the
//! launch identity, any shutdown values and the acknowledgements. It cannot
//! start a VM or replay an interrupted launch.
mod handoff;
use super::{
    Client, Phase, Project, QuitSignals, Run, RuntimeFile, Store, bundled, interrupted_exit, state,
};
use crate::{
    native::https::{ACQUIRE, DirectRoutes, RouteLease},
    process,
    saved::direct::{
        Lifetime,
        hooks::{Caller, Journal},
    },
};
use hack_runtime_core::service::frame;
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

pub(crate) const ARG: &str = "--internal-direct-owner";
const FRAME: usize = 128 * 1024;
const ACK: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    parent: u32,
    root: PathBuf,
    home: PathBuf,
    binary: PathBuf,
    branch: Option<String>,
    run: Run,
    routes: Option<DirectRoutes>,
    shutdown: Option<String>,
    ownership_receipt: Option<String>,
}

fn receive(peer: &UnixStream, expected: u8, timeout: Duration) -> Option<()> {
    // Registration and publication must settle even on interruption.
    // The mapping and its lifetime token decide who owns cleanup.
    process::unix::reply::receive(
        peer,
        expected,
        Instant::now() + timeout,
        &AtomicUsize::new(0),
    )
}

pub(super) struct Detached {
    peer: UnixStream,
    child: Child,
    pub token: Lifetime,
}
impl Detached {
    pub fn prepare(
        mut command: Command,
        client: &Client<'_>,
        store: &Store,
        run: &Run,
        routes: Option<&DirectRoutes>,
        shutdown: Option<(&str, &crate::compose::NativeHooks)>,
    ) -> Option<Self> {
        store.preparing(run)?;
        let delivery = match shutdown {
            Some((_, hooks)) => Some(handoff::Delivery::prepare(hooks)?),
            None => None,
        };
        let registration = Registration {
            parent: std::process::id(),
            root: client.project.root.clone(),
            home: client.home.into(),
            binary: client.binary.into(),
            branch: client.branch.map(str::to_owned),
            run: run.clone(),
            routes: routes.cloned(),
            shutdown: shutdown.map(|(key, _)| key.to_owned()),
            ownership_receipt: match shutdown {
                Some((_, hooks)) => hooks.receipt(client.signal)?,
                None => None,
            },
        };
        let bytes = serde_json::to_vec(&registration).ok()?;
        let (mut peer, child) = UnixStream::pair().ok()?;
        peer.set_write_timeout(Some(ACK)).ok()?;
        command
            .env_clear()
            .current_dir(&client.project.root)
            .stdin(Stdio::from(OwnedFd::from(child)))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for key in [
            "PATH",
            "HOME",
            "TMPDIR",
            // Retire managed sessions through the same isolated tmux socket.
            "TMUX_TMPDIR",
            "USER",
            "LOGNAME",
            "HACK_ASSETS_DIR",
            "HACK_HOME",
            "HACK_GLOBAL_CONFIG_PATH",
            "HACK_NATIVE_CADDY_BINARY",
            "HACK_NATIVE_CADDY_SHA256",
            "HACK_NATIVE_HTTPS_PORT",
        ] {
            if let Some(v) = std::env::var_os(key) {
                command.env(key, v);
            }
        }
        crate::native::lifecycle_child(&mut command)?;
        command.env("HACK_NATIVE_HOME", client.home);
        process::session(&mut command);
        client.check(store)?;
        let mut child = command.spawn().ok()?;
        drop(command);
        frame::write_by(&mut peer, &bytes, FRAME, Instant::now() + ACK).ok()?;
        if let Some(delivery) = delivery {
            delivery.send(&mut peer, &mut child, client, store, run)?;
        }
        receive(&peer, b'P', ACK)?;
        let token = Lifetime::capture(store, run)?;
        if token.pid() != child.id() || child.try_wait().ok()?.is_some() {
            return None;
        }
        // Once the worker has acknowledged registration, the caller must
        // withdraw the mapping before closing the channel, even on a signal.
        Some(Self { peer, child, token })
    }

    fn release(&mut self, signal: &AtomicUsize, https: bool) -> Option<()> {
        self.peer.write_all(b"R").ok()?;
        let until = Instant::now() + ACK + if https { ACQUIRE } else { Duration::ZERO };
        process::unix::reply::receive(&self.peer, b'A', until, signal)?;
        self.token.check()?;
        self.child.try_wait().ok()?.is_none().then_some(())
    }
}

pub(super) struct Monitor {
    token: Lifetime,
    lease: Box<RouteLease>,
    shutdown: Option<Shutdown>,
}

impl Monitor {
    fn new(token: Lifetime) -> Self {
        Self {
            token,
            lease: Box::default(),
            shutdown: None,
        }
    }
    fn attach(
        &mut self,
        client: &Client<'_>,
        store: &Store,
        routes: Option<&DirectRoutes>,
    ) -> Option<()> {
        let live = || self.token.check().is_some() && client.check(store).is_some();
        if let Some(routes) = routes {
            routes.acquire(
                &mut self.lease,
                &client.project.root,
                &client.candidate()?,
                store.run()?,
                live,
            )?;
        }
        live().then_some(())
    }
    fn complete(mut self) -> Option<()> {
        self.token.check()?;
        self.lease.release_direct()?;
        self.token.complete()
    }
}

enum Attempt {
    Local(Monitor),
    Detached(Detached),
}

impl Attempt {
    fn begin(
        exe: &Path,
        client: &Client<'_>,
        store: &Store,
        run: &Run,
        routes: Option<&DirectRoutes>,
        shutdown: Option<(&str, &crate::compose::NativeHooks)>,
    ) -> Option<Self> {
        if run.detached {
            let mut command = Command::new(exe);
            command.arg(ARG);
            Detached::prepare(command, client, store, run, routes, shutdown).map(Self::Detached)
        } else {
            Lifetime::begin(store, run)
                .map(Monitor::new)
                .map(Self::Local)
        }
    }
    fn token(&self) -> &Lifetime {
        match self {
            Self::Local(monitor) => &monitor.token,
            Self::Detached(helper) => &helper.token,
        }
    }
    fn withdrawn(self) -> Option<()> {
        match self {
            Self::Local(owner) => owner.complete(),
            Self::Detached(Detached {
                peer,
                mut child,
                token,
            }) => {
                drop(peer);
                let until = Instant::now() + ACK;
                loop {
                    if let Some(status) = child.try_wait().ok()? {
                        return (status.success() && token.acknowledged()?).then_some(());
                    }
                    if Instant::now() >= until {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }
    fn alive(&mut self) -> Option<()> {
        self.token().check()?;
        match self {
            Self::Local(monitor) => (!monitor.lease.lost()).then_some(()),
            Self::Detached(child) => child.child.try_wait().ok()?.is_none().then_some(()),
        }
    }
    fn release(
        &mut self,
        client: &Client<'_>,
        store: &Store,
        routes: Option<&DirectRoutes>,
    ) -> Option<()> {
        match self {
            Self::Local(monitor) => monitor.attach(client, store, routes),
            Self::Detached(helper) => helper.release(client.signal, routes.is_some()),
        }
    }
}

/// Failed handoffs still own the new attempt under the operation lock.
/// A lost reply can mean a live VM. Confirm the same mapping with the runtime
/// before cleanup, and retain an uncertain mapping for explicit recovery.
type Started = Result<(super::status::Status, Option<Monitor>), crate::compose::HookFailure>;

pub(super) fn launch(
    exe: &Path,
    change: &super::submit::Start<'_>,
    store: &mut Store,
    run: &Run,
    hooks: crate::compose::NativeHooks,
) -> Option<Started> {
    let client = change.client;
    let withdraw = |store: &mut Store, run: &Run| {
        state::withdraw(store, change.lock, run)?;
        hooks.abort_start(|| state::retire_processes(client, store, change.lock, &hooks))
    };
    let Some(routes) = change.routes() else {
        withdraw(store, run)?;
        return None;
    };
    if let Err(error) = hooks.before(client.signal, || change.current(store)) {
        // No up was sent. Keep the enrollment and retire only this attempt.
        withdraw(store, run)?;
        return Some(Err(error));
    }
    #[cfg(direct_authored)]
    let prepared;
    #[cfg(direct_authored)]
    let run = if run.host_processes.is_some() {
        let Some(ready) = change.start_processes(store, run, &hooks) else {
            withdraw(store, run)?;
            return Some(Err(crate::compose::HookFailure::Process));
        };
        prepared = ready;
        &prepared
    } else {
        run
    };
    let generation = if hooks.has_owner_work() {
        let Ok(id) = crate::process::uuid() else {
            withdraw(store, run)?;
            return None;
        };
        Some(id.replace('-', ""))
    } else {
        None
    };
    let Some(mut owner) = Attempt::begin(
        exe,
        client,
        store,
        run,
        routes.as_ref(),
        generation.as_deref().map(|key| (key, &hooks)),
    ) else {
        withdraw(store, run)?;
        return None;
    };
    // Registration can wait on the worker. Keep the same process record
    // and helper claims through the actual guest request.
    if client.check(store).is_none() || hooks.receipt(client.signal).is_none() {
        state::withdraw(store, change.lock, run)?;
        let cleaned =
            hooks.abort_start(|| state::retire_processes(client, store, change.lock, &hooks));
        owner.withdrawn()?;
        cleaned?;
        return Some(Err(crate::compose::HookFailure::Changed));
    }
    let mut result = change.boot(store, run, owner.token());
    let attached = result.is_some()
        && interrupted_exit(client.signal).is_none()
        && owner.release(client, store, routes.as_ref()).is_some();
    let failure = if attached && interrupted_exit(client.signal).is_none() {
        hooks
            .after(client.signal, || {
                owner.token().check()?;
                change.current(store)
            })
            .and_then(|()| {
                if hooks.has_after() {
                    // A successful host command is not proof that the same VM
                    // still serves this project. Refresh the reply under lock.
                    let mut confirm = || {
                        let (live, status) = result.as_mut()?;
                        let fresh = client.status(store, live)?;
                        change.confirm(&fresh)?;
                        owner.alive()?;
                        *status = fresh;
                        Some(())
                    };
                    confirm().ok_or(crate::compose::HookFailure::Unavailable)?;
                }
                if let Some(key) = &generation {
                    owner
                        .alive()
                        .and_then(|()| change.current(store))
                        .and_then(|()| hooks.receipt(client.signal))
                        .ok_or(crate::compose::HookFailure::Changed)?;
                    if hooks.has_stop() {
                        Journal::owe(store, change.lock, key)
                            .ok_or(crate::compose::HookFailure::Unavailable)?;
                    }
                }
                Ok(())
            })
            .err()
    } else {
        None
    };
    if !attached || failure.is_some() || interrupted_exit(client.signal).is_some() {
        let current = result.as_ref().map_or(run, |(live, _)| live);
        retire_owned(client, store, change.lock, current, owner.token())?;
        hooks.abort_start(|| state::retire_processes(client, store, change.lock, &hooks))?;
        match owner {
            Attempt::Local(token) => token.complete()?,
            Attempt::Detached(helper) if attached => helper.token.wait(client.signal)?,
            Attempt::Detached(_) => {}
        }
        return failure.map(Err);
    }
    let local = match owner {
        Attempt::Local(mut monitor) => {
            monitor.shutdown = generation.map(|generation| Shutdown { hooks, generation });
            Some(monitor)
        }
        Attempt::Detached(_) => None,
    };
    Some(Ok((result?.1, local)))
}

// Keep the original runtime pin and scope checks while handling a signal.
// A separate flag lets this bounded cleanup finish after the first interrupt.
fn retire_owned(
    client: &Client<'_>,
    store: &mut Store,
    held: &crate::saved::direct::Operation,
    run: &Run,
    token: &Lifetime,
) -> Option<()> {
    token.check()?;
    let valid = || {
        client.pin.check(client.binary)?;
        (client.authority)()
    };
    let cleanup = Client {
        project: client.project,
        branch: client.branch,
        home: client.home,
        binary: client.binary,
        pin: RuntimeFile::open(client.binary)?,
        signal: &AtomicUsize::new(0),
        validate: &valid,
        authority: &valid,
    };
    state::stop_guest(&cleanup, store, held, run, Some(token))?;
    state::publish_idle(store, held, run)
}

fn monitor(store: &Store, owner: &Monitor, signal: &AtomicUsize) -> Option<bool> {
    #[cfg(target_os = "macos")]
    let queue = store.notifications();
    loop {
        owner.token.check()?;
        if store.stopped()? {
            return Some(true);
        }
        if interrupted_exit(signal).is_some() || owner.lease.lost() {
            return Some(false);
        }
        #[cfg(target_os = "macos")]
        if let Some(ref fd) = queue {
            use std::os::fd::AsRawFd;
            let mut poll = libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let n = unsafe { libc::poll(&mut poll, 1, 1000) };
            if n >= 0 || io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

// A foreground signal retires only the boot that this process observed. A
// concurrent down holds the same operation lock and owns the retirement.
pub(super) fn serve(client: &Client<'_>, store: &mut Store, owner: Monitor) -> Option<()> {
    finish(client, store, owner, true)
}
// A foreground signal can race a separate down command. Both operations
// serialize on the project lock. A foreground owner consumes only its own
// generation, and a completed external stop only needs acknowledgement.
struct Shutdown {
    hooks: crate::compose::NativeHooks,
    generation: String,
}

fn stop_owner(
    client: &Client<'_>,
    store: &mut Store,
    held: &crate::saved::direct::Operation,
    mut owner: Monitor,
) -> Option<()> {
    let run = store.run()?.clone();
    let Some(Shutdown { hooks, generation }) = owner.shutdown.take() else {
        retire_owned(client, store, held, &run, &owner.token)?;
        return owner.complete();
    };
    let signals = QuitSignals::listen().ok()?;
    let mut journal = Journal::load(store)?;
    let caller = Caller::Owner(&generation);
    let valid = || {
        owner.token.check()?;
        client.pin.check(client.binary)?;
        (client.authority)()
    };
    let before = journal.before(store, held, caller, |current| {
        hooks.down(false, &signals.status, || {
            valid()?;
            current()
        })
    })?;
    // An interrupted owner still cleans up its own VM. A failed before
    // phase records before-failed and never grants the after phase.
    valid()?;
    let marked = hooks.mark_stopping(&signals.status, &run);
    retire_owned(client, store, held, &run, &owner.token)?;
    owner.token.check()?;
    owner.lease.release_direct()?;
    marked?;
    state::retire_processes(client, store, held, &hooks)?;
    if hooks
        .release_helpers(|| {
            valid()?;
            store.check()?;
            held.check()
        })
        .is_none()
    {
        // The lifetime only acknowledges VM and route retirement. A later
        // down may finish the same marked ledger without replaying hooks.
        owner.token.complete()?;
        return None;
    }
    let after = journal.after(store, held, caller, |current| {
        hooks.down(true, &signals.status, || {
            valid()?;
            current()
        })
    });
    owner.token.complete()?;
    if before.is_err() || after?.is_err() {
        crate::output::diagnostic(
            "Native shutdown hook failed. The VM stopped and retained its data.",
        );
    }
    Some(())
}

fn finish(client: &Client<'_>, store: &mut Store, owner: Monitor, attached: bool) -> Option<()> {
    if !attached || !monitor(store, &owner, client.signal)? {
        let until = Instant::now() + Duration::from_secs(60);
        while !store.stopped()? {
            // The launch command can have been killed while it held the project.
            crate::saved::direct::settle(client.project, client.branch);
            if let Some(mut held) = store.acquire() {
                if owner.shutdown.is_some() {
                    held.uncover()?;
                }
                return stop_owner(client, store, &held, owner);
            }
            if Instant::now() >= until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    owner.complete()
}

pub(crate) fn worker(exe: &Path) -> Option<()> {
    let mut peer = UnixStream::from(io::stdin().as_fd().try_clone_to_owned().ok()?);
    if !peer.local_addr().ok()?.is_unnamed() || !peer.peer_addr().ok()?.is_unnamed() {
        return None;
    }
    peer.set_write_timeout(Some(ACK)).ok()?;
    let signals = QuitSignals::listen().ok()?;
    let data = frame::read_by(&mut peer, Instant::now() + ACK, FRAME).ok()?;
    let request: Registration = serde_json::from_slice(&data).ok()?;
    if request.parent <= 1 || request.parent != unsafe { libc::getppid() } as u32 {
        return None;
    }
    let project = Project::exact(&request.root, &request.root.join(".hack"))?;
    let branch = request.branch.as_deref();
    let home = &request.home;
    let binary = &request.binary;
    let valid = || {
        let actual =
            bundled(exe).or_else(|| crate::standard::binary(exe, crate::standard::identity()?))?;
        (project.unchanged() && &actual == binary).then_some(())
    };
    valid()?;
    let client = Client {
        project: &project,
        branch,
        home,
        binary,
        pin: RuntimeFile::pin_executable(binary, true)?,
        signal: &signals.status,
        validate: &valid,
        authority: &valid,
    };
    let store = Store::open(&project, home, branch, false)?;
    store.preparing(&request.run)?;
    // Only the generation crosses the private registration channel.
    // The worker pins its own configuration before acknowledging prepare.
    let shutdown = if let Some(generation) = request.shutdown {
        let batch = handoff::accept(&mut peer, request.parent)?;
        let hooks = if store.authored() {
            #[cfg(direct_authored)]
            {
                super::authored::stop_hooks(&client, &request.run, Some(batch.as_ref()?))?
            }
            #[cfg(not(direct_authored))]
            return None;
        } else {
            let compose = crate::compose::Compose::read(&project, &project.root)?;
            crate::compose::NativeHooks::for_worker(
                &project,
                &crate::settings::home()?,
                &compose,
                branch,
                &request.run,
                batch.as_ref(),
                &signals.status,
            )?
        };
        if hooks.receipt(client.signal)? != request.ownership_receipt {
            return None;
        }
        Some(Shutdown { hooks, generation })
    } else {
        if request.ownership_receipt.is_some() {
            return None;
        }
        None
    };
    let token = Lifetime::begin(&store, &request.run)?;
    peer.write_all(b"P").ok()?;
    // A closed parent socket can mean that the running mapping committed
    // just before the parent exited. Only that exact publication counts.
    let released = receive(
        &peer,
        b'R',
        Duration::from_millis(super::prepare::MAX_START_MS + 60_000),
    )
    .is_some();
    let deadline = Instant::now() + ACK;
    let mut live = loop {
        if let Some(live) = Store::open(&project, home, branch, false) {
            break live;
        }
        token.check()?;
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let mapping = live.run()?;
    let mut expected = request.run;
    if !matches!(mapping.direct.phase, Phase::Running | Phase::Idle) {
        return None;
    }
    expected.direct = mapping.direct.clone();
    if &expected != mapping {
        return None;
    }
    token.check()?;
    if mapping.direct.phase == Phase::Idle {
        return token.complete();
    }
    let mut owner = Monitor::new(token);
    owner.shutdown = shutdown;
    let attached = owner
        .attach(&client, &live, request.routes.as_ref())
        .is_some();
    if released {
        let _ = peer.write_all(if attached { b"A" } else { b"N" });
    }
    drop(peer);
    finish(&client, &mut live, owner, attached)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved::direct::{
        Binding,
        tests::{fixture, sample},
    };
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn detached_owner_acknowledges_external_stop_even_if_parent_disconnects() {
        let marker = ARG.trim_start_matches('-');
        if std::env::args().any(|a| a == marker) {
            worker(&std::env::current_dir().unwrap().join("test-cli")).expect("detached owner");
            return;
        }
        for case in ["withdraw", "withdraw-local", "disconnect", "attached"] {
            let (_base, project, home) = fixture();
            let binary = project.root.join("hack-native");
            fs::write(&binary, "#!/bin/sh\nexit 3\n").unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
            let mut store = Store::open(&project, &home, None, true).unwrap();
            let held = store.acquire().unwrap();
            let mut run = sample(&store);
            store.publish(&held, run.clone()).unwrap();
            run.direct.phase = Phase::Idle;
            store.publish(&held, run.clone()).unwrap();
            run.direct.phase = Phase::Starting;
            run.run = "4".repeat(32);
            store.publish(&held, run.clone()).unwrap();
            let client = Client {
                project: &project,
                branch: None,
                home: &home,
                binary: &binary,
                pin: RuntimeFile::open(&binary).unwrap(),
                signal: &AtomicUsize::new(0),
                validate: &|| Some(()),
                authority: &|| Some(()),
            };
            if case == "withdraw-local" {
                let monitor = Monitor::new(Lifetime::begin(&store, &run).unwrap());
                let observer = Lifetime::capture(&store, &run).unwrap();
                state::withdraw(&mut store, &held, &run).unwrap();
                Attempt::Local(monitor).withdrawn().unwrap();
                assert_eq!(observer.acknowledged(), Some(true));
                continue;
            }
            let mut command = Command::new(std::env::current_exe().unwrap());
            command.args([
                "--exact",
                concat!(
                    module_path!(),
                    "::detached_owner_acknowledges_external_stop_even_if_parent_disconnects"
                )
                .split_once("::")
                .unwrap()
                .1,
                marker,
            ]);
            let mut owner = Detached::prepare(command, &client, &store, &run, None, None).unwrap();
            assert_ne!(owner.token.pid(), std::process::id());
            if case == "withdraw" {
                let observer = Lifetime::capture(&store, &run).unwrap();
                state::withdraw(&mut store, &held, &run).unwrap();
                Attempt::Detached(owner).withdrawn().unwrap();
                assert_eq!(observer.acknowledged(), Some(true));
                continue;
            }
            run.direct = Binding {
                phase: Phase::Running,
                boot: Some(process::uuid().unwrap()),
            };
            store.publish(&held, run.clone()).unwrap();
            let monitor = Lifetime::capture(&store, &run).unwrap();
            let mut child = if case == "disconnect" {
                let Detached { peer, child, .. } = owner;
                drop(peer);
                child
            } else {
                owner.release(client.signal, false).unwrap();
                owner.child
            };
            drop(held);
            let held = store.acquire().unwrap();
            // The disconnected child may observe the stop before the running
            // mapping. An idle record still has to match the exact attempt.
            run.direct = Binding {
                phase: Phase::Idle,
                boot: None,
            };
            store.publish(&held, run).unwrap();
            let until = Instant::now() + ACK;
            loop {
                if let Some(result) = child.try_wait().unwrap() {
                    assert!(result.success());
                    break;
                }
                assert!(Instant::now() < until, "child did not observe shutdown");
                std::thread::sleep(Duration::from_millis(10));
            }
            monitor.wait(client.signal).unwrap();
        }
    }
}
