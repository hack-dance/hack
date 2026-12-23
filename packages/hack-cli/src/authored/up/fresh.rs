//! Foreground and detached authored startup. The launcher and its child independently
//! select the project, installation, metadata and exact compiler review.
//! Admission starts only after the launcher confirms those selections.
//! A disconnect before handoff asks this frontend to stop its own child.
mod attachment;
mod channel;
pub(super) use attachment::Attachment;
mod pool;
mod restart;
mod runtime;
#[cfg(test)]
mod tests;

use super::*;
use crate::{
    process::{
        KEY_MATERIAL, exit_ready,
        unix::reply::{closed, next, receive, waiting},
    },
    saved::Admission,
};
use environment::Launch;
use hack_runtime_core::{
    provider::{self, graph::native::selection},
    service::frame,
};
use runtime::Runtime;
use std::{
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::PathBuf,
    process::{Command, Stdio},
};

pub(crate) const ARG: &str = "--internal-authored-owner";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    detached: bool,
    run: String,
    review: String,
    root: PathBuf,
    registration: Option<[u8; 32]>,
    executable: PathBuf,
    home: PathBuf,
    policy: [u8; 32],
    storage: Option<[u8; 32]>,
    route: Option<[u8; 32]>,
    remaining_ms: u64,
}

fn budget(doc: &Value) -> Option<Duration> {
    let value = std::env::var_os("HACK_COMPOSE_STARTUP_TIMEOUT_MS");
    if value.is_none()
        && let Some(seconds) = config::authored_timeout(doc)
    {
        return (1..=300)
            .contains(&seconds)
            .then(|| Duration::from_secs(seconds as u64));
    }
    startup_budget(value.as_deref()).ok()
}

fn running(
    candidate: &Candidate,
    deadline: Instant,
    signal: &AtomicUsize,
    run: Option<&str>,
) -> Option<()> {
    let required = run.map(str::to_owned);
    let home = candidate.checkout.clone();
    let binary = candidate.executable.clone();
    bounded_read(
        signal,
        deadline
            .checked_duration_since(Instant::now())?
            .min(Duration::from_secs(30)),
        move || {
            let mut selected = Candidate::discover_installed(&home).ok()?;
            selected.executable = binary;
            let status = provider::status(&selected).ok()?;
            if let Some(run) = required
                && !status.live_runs.as_ref()?.contains(&run)
            {
                return None;
            }
            (status.phase == "running" && status.process_alive == Some(true)).then_some(())
        },
    )?
}

/// The Ready line is a proposal. Ask the authenticated owner independently
/// and compare its complete membership and all readiness goals.
#[cfg(target_os = "macos")]
fn observe(candidate: &Candidate, run: &str) -> Option<Value> {
    use provider::graph::native::foreground::{self, Action, RequestOptions};
    foreground::request(
        candidate,
        RequestOptions {
            run,
            action: Action::Status,
        },
    )
    .ok()
}
#[cfg(not(target_os = "macos"))]
fn observe(_: &Candidate, _: &str) -> Option<Value> {
    None
}

fn goals(value: Value, run: &str, ready: &Receipt) -> Option<()> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "lowercase", tag = "outcome")]
    enum Result {
        Status { snapshot: Snapshot },
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Response {
        version: u8,
        kind: String,
        run: String,
        review: String,
        result: Result,
    }
    use hack_runtime_core::project::execution::Condition;
    let response: Response = serde_json::from_value(value).ok()?;
    if response.version != 2
        || response.kind != "native-graph-control-reply"
        || response.run != run
        || response.review != ready.review().review_id()
    {
        return None;
    }
    let Result::Status { snapshot } = response.result;
    let receipt = snapshot.receipt;
    receipt.verify_observation(ready).ok()?;
    if receipt.phase() != ready.phase() || snapshot.observations.keys().ne(ready.readiness().keys())
    {
        return None;
    }
    for (key, goal) in ready.readiness() {
        match (goal, snapshot.observations.get(key)?.as_ref()?) {
            (Condition::Healthy, Observation::Running { health }) if health == "healthy" => (),
            (Condition::Started, Observation::Running { health }) if health != "unhealthy" => (),
            (Condition::Started | Condition::Completed, Observation::Exited { code: 0 }) => (),
            _ => return None,
        }
    }
    Some(())
}

fn live(
    candidate: &Candidate,
    launch: &Launch,
    receipt: &Receipt,
    deadline: Instant,
    signal: &AtomicUsize,
) -> Option<()> {
    let home = candidate.checkout.clone();
    let binary = candidate.executable.clone();
    let run = launch.run().to_owned();
    let value = bounded_read(
        signal,
        deadline
            .checked_duration_since(Instant::now())?
            .min(Duration::from_secs(45)),
        move || {
            let mut selected = Candidate::discover_installed(&home).ok()?;
            selected.executable = binary;
            observe(&selected, &run)
        },
    )??;
    goals(value, launch.run(), receipt)
}

// A worker sends F only after dropping its admission. It has no work
// left to do. Require a clean exit and EOF with no trailing frame.
fn confirm_refusal(
    mut worker: std::process::Child,
    peer: UnixStream,
    signal: &AtomicUsize,
) -> Option<()> {
    let by = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(status) = worker.try_wait().ok()? {
            return (status.success() && closed(&peer) && interrupted_exit(signal).is_none())
                .then_some(());
        }
        if Instant::now() >= by || interrupted_exit(signal).is_some() {
            // Only this unreaped child is ours. A stopped worker cannot
            // handle a graceful shutdown after the final frame.
            let _ = worker.kill();
            let _ = worker.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

struct Context<'a> {
    detached: bool,
    project: &'a Project,
    branch: Option<&'a str>,
    candidate: &'a Candidate,
    cmd: &'a Invocation,
    draft: environment::Draft,
    policy: pool::Dependencies,
    deadline: Instant,
    signal: &'a AtomicUsize,
}

impl Context<'_> {
    fn check_policy(&self, binary: &RuntimeFile) -> Option<()> {
        binary.check(&self.candidate.executable)?;
        self.draft.check_artifacts(self.candidate, self.signal)?;
        (self.project.unchanged()
            && interrupted_exit(self.signal).is_none()
            && pool::Dependencies::read(self.project, &self.draft, self.cmd)? == self.policy)
            .then_some(())
    }

    fn resolve(
        &self,
        pins: &hack_runtime_core::project::native::ImagePins,
        deadline: Instant,
    ) -> Option<Launch> {
        // Prepare a fresh, bounded private selection after boot and downloads.
        // The earlier selection is never renewed or used for delivery.
        self.draft.check_artifacts(self.candidate, self.signal)?;
        let draft = environment::Requested::parse(self.cmd)?.for_run(
            self.project,
            self.branch,
            self.candidate,
            deadline,
            self.signal,
            self.draft.run().to_owned(),
        )?;
        if draft.review() != self.draft.review()
            || draft.route_identity() != self.draft.route_identity()
            || draft.storage_identity() != self.draft.storage_identity()
            || pool::Dependencies::read(self.project, &draft, self.cmd)? != self.policy
        {
            return None;
        }
        self.draft.check_artifacts(self.candidate, self.signal)?;
        draft.resolve(self.candidate, pins)
    }

    fn start(
        &self,
        exe: &Path,
        fresh: impl Fn() -> Option<()>,
    ) -> pool::Attempt<(Receipt, Option<Attachment>)> {
        let (project, branch, candidate, deadline, signal) = (
            self.project,
            self.branch,
            self.candidate,
            self.deadline,
            self.signal,
        );
        let draft = &self.draft;
        let request = Start {
            detached: self.detached,
            run: draft.run().into(),
            review: draft.review().review_id().into(),
            policy: self.policy.identity()?,
            storage: draft.storage_identity(),
            route: draft.route_identity(),
            root: project.root.clone(),
            registration: project.registration_identity(),
            home: candidate.checkout.clone(),
            executable: candidate.executable.clone(),
            remaining_ms: deadline.checked_duration_since(Instant::now())?.as_millis() as u64,
        };
        let (mut peer, child) = UnixStream::pair().ok()?;
        peer.set_write_timeout(Some(Duration::from_secs(1))).ok()?;
        let (writer, slot) = channel::pair().ok()?;
        let mut command = Command::new(exe);
        command
            .arg(ARG)
            .args(std::env::args_os().skip(1))
            .stdin(Stdio::from(OwnedFd::from(child)))
            .stdout(slot)
            .stderr(Stdio::null());
        for key in KEY_MATERIAL {
            command.env_remove(key);
        }
        runtime::session(&mut command);
        fresh()?;
        let mut frontend = command.spawn().ok()?;
        drop(command);
        let result = (|| {
            frame::write_by(
                &mut peer,
                &serde_json::to_vec(&request).ok()?,
                16 * 1024,
                deadline,
            )
            .ok()?;
            receive(&peer, b'P', deadline, signal)?;
            draft.check(candidate, signal)?;
            if pool::Dependencies::read(project, draft, self.cmd)? != self.policy {
                return None;
            }
            fresh()?;
            peer.write_all(b"G").ok()?;
            let (pins, deadline) = match self.resolutions(&mut peer)? {
                Ok(ready) => ready,
                Err(refused) => return Some(Err(refused)),
            };
            let mut launch = self.resolve(&pins, deadline)?;
            let delivery = launch.delivery(candidate, signal)?;
            draft.check_artifacts(candidate, signal)?;
            peer.write_all(b"V").ok()?;
            frame::write_by(
                &mut peer,
                &delivery.fingerprint,
                frame::CONTROL_FRAME_LIMIT,
                deadline,
            )
            .ok()?;
            if let Some(input) = delivery.input {
                receive(&peer, b'D', deadline, signal)?;
                draft.check_artifacts(candidate, signal)?;
                launch.check(candidate, signal)?;
                input.send(writer, signal).ok()?;
            } else {
                drop(writer)
            }
            receive(&peer, b'R', deadline, signal)?;
            let mut saved = Selection::read(project, &candidate.checkout, branch, candidate)?;
            saved.live_stop()?;
            if saved.detached != self.detached
                || saved.run.as_deref() != Some(launch.run())
                || saved.receipt.as_ref()?.review() != launch.review()
            {
                return None;
            }
            launch.check(candidate, signal)?;
            saved.check()?;
            if exit_ready(&frontend).ok()?
                || Instant::now() >= deadline
                || interrupted_exit(signal).is_some()
            {
                return None;
            }
            peer.write_all(b"K").ok()?;
            receive(&peer, b'A', deadline, signal)?;
            saved.receipt.map(Ok)
        })();
        let receipt = match result {
            Some(Ok(receipt)) => receipt,
            Some(Err(refused)) => {
                confirm_refusal(frontend, peer, signal)?;
                return Some(Err(refused));
            }
            None => {
                drop(peer);
                runtime::terminate(&frontend);
                let _ = frontend.wait();
                return None;
            }
        };
        let attachment = (!self.detached).then(|| Attachment::new(peer, frontend));
        Some(Ok((receipt, attachment)))
    }

    fn serve(&self, peer: &mut UnixStream, binary: &RuntimeFile, reader: UnixStream) -> Option<()> {
        let (project, branch, candidate, deadline, signal) = (
            self.project,
            self.branch,
            self.candidate,
            self.deadline,
            self.signal,
        );
        self.check_policy(binary)?;
        self.draft.check(candidate, signal)?;
        peer.write_all(b"P").ok()?;
        receive(peer, b'G', deadline, signal)?;
        self.check_policy(binary)?;
        let mut held = Admission::begin(
            project,
            &candidate.checkout,
            branch,
            candidate,
            self.draft.run(),
            signal,
        )?;
        let (pins, deadline) = match self.acquire(peer, &held, binary)? {
            Ok(ready) => ready,
            Err(refused) => {
                // No source, delivery, project owner or image request exists.
                // Never claim a clean refusal with a pending reservation.
                return pool::refused(peer, held, refused);
            }
        };
        let launch = &self.resolve(&pins, deadline)?;
        receive(peer, b'V', deadline, signal)?;
        let fingerprint = frame::read_by(peer, deadline, frame::CONTROL_FRAME_LIMIT).ok()?;
        launch.accepts(&fingerprint)?;
        let private = launch.private_input().then_some(reader);
        let check = || {
            self.check_policy(binary)?;
            launch.check(candidate, signal)
        };
        check()?;
        let source = held.source(launch.source(), signal)?;
        let select = (|| {
            let planned = selection::Source::read(&source)
                .ok()?
                .select(candidate, deadline)
                .ok()?;
            if planned.review() != launch.review() {
                return None;
            }
            planned.assert_fresh(candidate).ok()?;
            check()?;
            held.check()?;
            waiting(peer).then_some(())?;
            Some(planned)
        })();
        let Some(selected) = select else {
            held.withdraw()?;
            return None;
        };
        let valid = |admission: &Admission, peer: &UnixStream| {
            check()?;
            admission.check()?;
            selected.assert_fresh(candidate).ok()?;
            waiting(peer).then_some(())
        };
        let mut runtime = held.dispatch(launch.review(), signal, |held| {
            Runtime::spawn(candidate, launch, &source, deadline, private, || {
                valid(held, peer)
            })
        })?;
        let mut route = crate::native::https::RouteLease::default();
        let handoff = (|| {
            runtime.connect(candidate, launch, signal, || valid(&held, peer))?;
            if launch.private_input() {
                peer.write_all(b"D").ok()?;
            }
            let receipt = runtime.ready(launch, || {
                Instant::now() < deadline && interrupted_exit(signal).is_none() && waiting(peer)
            })?;
            if let Some(publication) = &launch.publication {
                valid(&held, peer)?;
                route.acquire(
                    publication,
                    candidate,
                    &receipt,
                    &mut held,
                    deadline,
                    || {
                        Instant::now() < deadline
                            && interrupted_exit(signal).is_none()
                            && waiting(peer)
                            && runtime.running().is_some()
                    },
                )?;
                valid(&held, peer)?;
            }
            let confirm = || {
                (!route.lost()).then_some(())?;
                runtime.running()?;
                live(candidate, launch, &receipt, deadline, signal)?;
                selected.assert_fresh(candidate).ok()?;
                check()?;
                runtime.running()?;
                waiting(peer).then_some(())
            };
            held.ready(&receipt, self.detached, signal, confirm)?;
            let _ = held.inventory(candidate);
            held.publish_stop(runtime.stop()?, signal, confirm)?;
            let _ = held.remember(&fingerprint);
            held.check()?;
            check()?;
            runtime.running()?;
            (!route.lost()).then_some(())?;
            peer.write_all(b"R").ok()?;
            receive(peer, b'K', deadline, signal)?;
            held.check()?;
            runtime.running()?;
            (!route.lost()).then_some(())?;
            peer.write_all(b"A").ok()?;
            runtime.handed_off();
            Some(())
        })();
        let launcher = if handoff.is_some() && !self.detached {
            Some(&*peer)
        } else {
            let _ = peer.shutdown(std::net::Shutdown::Both);
            None
        };
        if handoff.is_none() {
            runtime.cancel();
        }

        // A later project edit must not strand the selected owner. At stop
        // only the pinned run, receipts and child can grant authority.
        let removed = runtime.supervise(
            signal,
            launcher,
            launch.run(),
            launch.review(),
            || route.lost(),
            || held.check(),
        )?;
        let result = held
            .retire(candidate, runtime.observed(), &removed, |lease| {
                route.release(lease)
            })
            .and_then(|()| held.release());
        runtime.answer(result.is_some());
        result.and(handoff)
    }
}

pub(crate) fn worker(exe: &Path, args: &[std::ffi::OsString]) -> Option<()> {
    if !cfg!(target_os = "macos") || native::platform_refusal().is_some() {
        return None;
    }
    native::standard_transport()?;
    let mut peer = UnixStream::from(io::stdin().as_fd().try_clone_to_owned().ok()?);
    peer.peer_addr().ok()?;
    let reader = channel::take(io::stdout().lock().as_fd())?;
    peer.set_write_timeout(Some(Duration::from_secs(1))).ok()?;
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let request: Start =
        serde_json::from_slice(&frame::read(&mut peer, Duration::from_secs(2), 16 * 1024).ok()?)
            .ok()?;
    let cmd = crate::cli::CLI.parse(args)?;
    let up = Up::parse(&cmd)?;
    if cmd.values("@services").next().is_some()
        || (!request.detached && (cmd.flag("json") || cmd.flag("detach")))
        || (request.detached && cmd.path == "up" && !cmd.flag("json") && !cmd.flag("detach"))
    {
        return None;
    }
    let project = Project::select_bound(&cmd)?.ok()?;
    let input = Authored::select(&project, project.origin(&cmd))?;
    let doc = hack_config_compiler::read_document(input.text.as_bytes()).ok()?;
    inputs::import_budget(&doc)?;
    if request.root != project.root || request.registration != project.registration_identity() {
        return None;
    }
    crate::standard::prepare(&cmd, exe)?.ok()?;
    if request.home != native::selected_home()?
        || request.executable != native::bundled(exe)?
        || config::selected_engine(Some((&doc, &project.root)))? != Engine::Native
    {
        return None;
    }
    let original_global = global()?;
    let deadline = Instant::now() + Duration::from_millis(request.remaining_ms).min(budget(&doc)?);
    let binary = RuntimeFile::open(&request.executable)?;
    let mut candidate = Candidate::discover_installed(&request.home).ok()?;
    candidate.executable = request.executable;
    if setup::inspect_home(&request.home).ok()?.state != InstallationState::Ready {
        return None;
    }
    let branch = cmd.value("branch");
    let draft =
        up.requested
            .for_run(&project, branch, &candidate, deadline, signal, request.run)?;
    let policy = pool::Dependencies::read(&project, &draft, &cmd)?;
    if draft.review().review_id() != request.review
        || policy.identity()? != request.policy
        || draft.route_identity() != request.route
        || draft.storage_identity() != request.storage
        || !input.unchanged()
        || original_global != global()?
    {
        return None;
    }
    let ctx = Context {
        detached: request.detached,
        project: &project,
        branch,
        candidate: &candidate,
        cmd: &cmd,
        draft,
        policy,
        deadline,
        signal,
    };
    ctx.serve(&mut peer, &binary, reader)
}

pub(super) struct Preparation<'a> {
    pub up: &'a Up<'a>,
    pub project: &'a Project,
    pub candidate: &'a Candidate,
    pub doc: &'a Value,
    pub start: Instant,
    pub signal: &'a AtomicUsize,
}
impl Preparation<'_> {
    pub(super) fn launch(
        &self,
        exe: &Path,
        check: impl Fn() -> Option<()>,
        timings: &mut Timings,
    ) -> Option<report::Answer> {
        let Self {
            up,
            project,
            candidate,
            doc,
            start,
            signal,
        } = *self;
        let branch = up.cmd.value("branch");
        let deadline = start + budget(doc)?;
        let name = doc["name"].as_str()?;
        let attempt = timings.measure("cli.owner.prepare", || {
            let selected = match up
                .requested
                .start(project, branch, candidate, deadline, signal)?
            {
                Ok(selected) => selected,
                Err(issue) => {
                    check()?;
                    return Some(Err(issue));
                }
            };
            let policy = pool::Dependencies::read(project, &selected, up.cmd)?;
            check()?;
            Some(Ok((selected, policy)))
        })?;
        let (draft, policy) = match attempt {
            Ok(pair) => pair,
            Err(issue) => return Some(report::unavailable(up.cmd, issue)),
        };
        let ctx = Context {
            detached: up.cmd.flag("json") || up.cmd.flag("detach"),
            project,
            branch,
            candidate,
            cmd: up.cmd,
            draft,
            policy,
            deadline,
            signal,
        };
        // All exits after the worker can receive its grant are final. In
        // particular a lost acknowledgement never delegates a second start.
        let result = ctx.start(exe, check);
        Some(match result {
            Some(Err(refused)) => refusal::capacity(up.cmd, exe, refused),
            Some(Ok((_, Some(owner)))) => report::Answer::Attached {
                owner,
                restart: (up.cmd.path == "restart").then_some(false),
            },
            Some(Ok((ready, None))) => {
                report::started(up.cmd, name, start, &ready, ctx.draft.address(), signal)
            }
            None => report::unconfirmed(up.cmd),
        })
    }
}
