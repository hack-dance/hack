//! Operations on a published generation only address the pinned container
//! IDs. Never run Compose up, remove a resource, or replay a command.
use super::*;
use crate::tui::Request;
use crate::{process::tool, project::Project};
use std::{
    io::IsTerminal,
    time::{Duration, Instant},
};
use wire::Pending;

const NOT_SUPPORTED: &str = "Adopted Compose supports retained-container start, restart, stop, ps, logs and exec only. Recreation, run and changed selections are unsupported; original data is retained. Values omitted.";
const EDITED: &str = "This project was converted with hack config adopt and its file changed. Run hack config adopt --rollback to go back; it keeps your edited file in Hack's adoption archive and prints its path.";
const TIMEOUT: &str =
    "Legacy adoption operation reached its caller deadline before it could finish; values omitted.";

/// Selection errors precede any Docker inspection or receipt rebind.
enum SelectionIssue {
    Receipt,
    Engine,
    Platform(String),
    Branch,
}

impl SelectionIssue {
    fn show(self, json: bool) -> io::Result<ExitCode> {
        match self {
            Self::Receipt => output::failure(
                json,
                "E_CONFIG_INVALID",
                "Legacy adoption selection is unsafe or interrupted. Use explicit adoption recovery; values omitted.",
            ),
            Self::Platform(message) => output::failure(json, "E_UNSUPPORTED_PLATFORM", &message),
            Self::Engine => output::failure(
                json,
                "E_NATIVE_PROJECT_UNSUPPORTED",
                "Native project configuration currently requires the Compose backend. The selected runtime was not changed. Rerun with HACK_RUNTIME_BACKEND=compose.",
            ),
            Self::Branch => output::failure(
                json,
                "E_NATIVE_PROJECT_UNSUPPORTED",
                crate::routes::SAVED_UNSUPPORTED,
            ),
        }
    }
}

struct Service<'a> {
    cmd: &'a Invocation,
    exe: &'a Path,
    project: Project,
    receipt: Record,
    request: Request<'a>,
    duration: Duration,
    deadline: Instant,
    color: bool,
    follow: bool,
}
struct Active {
    saved: Saved,
    plan: Plan,
    native: Artifact,
}
impl Active {
    fn load(store: &mut Store, recover: bool, deadline: Instant) -> Answer<Self> {
        if !recover && store.current.pending.is_some() {
            return Err(BUSY);
        }
        let p = store.current.publication.as_ref().ok_or(INVALID)?;
        if p.phase != Phase::Active
            || p.edited.is_some()
            || store.current.prepared.as_ref() != Some(&p.generation)
        {
            return Err(INVALID);
        }
        let expected = p.native.as_ref().ok_or(INVALID)?.clone();
        let saved = Saved::load(store, &p.generation).ok_or(INVALID)?;
        if saved.meta.adoption_generation_version != store.current.adoption_receipt_version
            || !expected.same_content(&saved.meta.files.candidate)
        {
            return Err(INVALID);
        }
        let mut plan = saved.plan().ok_or(UNSUPPORTED)?;
        plan.deadline = Some(deadline);
        saved.observe(store, &plan).ok_or(INVALID)?;
        let (native, edited) = saved.classify().ok_or(INVALID)?;
        if edited {
            return Err(EDITED);
        }
        if native != expected {
            let mut next = store.current.clone();
            next.publication.as_mut().ok_or(INVALID)?.native = Some(native.clone());
            store
                .save(next, || {
                    saved.originals(true, false)?;
                    saved.installed(&native)
                })
                .ok_or(CHANGED)?;
        }
        Ok(Self {
            saved,
            plan,
            native,
        })
    }
    fn files(&self) -> Option<()> {
        self.saved.originals(true, false)?;
        self.saved.installed(&self.native)
    }
    fn current(&self, store: &Store) -> Option<()> {
        self.files()?;
        store.check()
    }
    fn observe(&self, store: &Store) -> Answer<proof::Proof> {
        let proof = self.saved.observe(store, &self.plan).ok_or(CHANGED)?;
        self.current(store).ok_or(CHANGED)?;
        Ok(proof)
    }
}
impl<'a> Service<'a> {
    fn select(
        cmd: &'a Invocation,
        exe: &'a Path,
        request: Request<'a>,
    ) -> Option<Result<Self, SelectionIssue>> {
        if !matches!(
            cmd.path.as_str(),
            "ps" | "logs" | "exec" | "run" | "up" | "down" | "restart" | "open"
        ) {
            return None;
        }
        let open = cmd.path == "open";
        if open
            && !cmd.only(&[
                "@target",
                "path",
                "project",
                "prefer",
                "branch",
                "json",
                "no-interactive",
            ])
        {
            return None;
        }
        let project = Project::adoption(cmd)?;
        let root = &project.root;
        let state = state_root(root);
        if settings::var("HACK_AUTOSTART_LOGIN")? == "1"
            || std::env::var_os("HACK_CONFIG_COMPILER_BINARY").is_some()
            || cmd.value("project").is_some() && settings::pending_candidate()
            || !absent(&state.join("recovery.lock"))
            || !absent(&state.join("mutation.lock"))
        {
            return None;
        }
        layout::retained(root)?;
        Directory::hold(&state, true)?;
        let receipt = Record::read(&state.join("receipt.json"), STATE)?;
        if let Some((bound, expected)) = crate::standard::adopted() {
            use sha2::{Digest, Sha256};
            if bound != &project
                || crate::standard::selected(root) != Some(Some(Engine::Compose))
                || <[u8; 32]>::from(Sha256::digest(receipt.contents())) != *expected
                || super::super::conflicting_files(&project) != Some(false)
            {
                return Some(Err(SelectionIssue::Receipt));
            }
        }
        let rec = match serde_json::from_slice::<Receipt>(receipt.contents()) {
            Ok(rec) => rec,
            Err(_)
                if open
                    && serde_json::from_slice::<serde_json::Value>(receipt.contents()).is_err() =>
            {
                receipt.unchanged()?;
                return Some(Err(SelectionIssue::Receipt));
            }
            Err(_) => return None,
        };
        if rec.kind != wire::KIND
            || !matches!(rec.adoption_receipt_version, 1 | 6)
            || rec.publication.as_ref()?.phase != Phase::Active
        {
            return None;
        }
        let saved = Saved::read(root, rec.prepared.as_ref()?)?;
        saved.plan()?;
        // The selected engine comes from the current command and settings,
        // never from a historical copy in the generation. The retained
        // manifest still owns every operation and validates the input.
        let input = crate::inputs::document(&project.dir.join("hack.project.json"))?;
        let document =
            input.and_then(|text| hack_config_compiler::read_document(text.as_bytes()).ok());
        if config::configured_engine(document.as_ref())? == Some(Engine::Native) {
            if cmd.path == "up"
                && !cmd.flag("always")
                && !cmd.flag("offline")
                && !cmd.flag("refresh-images")
                && cmd.value("target").is_none()
                && let Some(issue) = crate::native::platform_refusal()
            {
                return Some(Err(SelectionIssue::Platform(issue)));
            }
            return Some(Err(SelectionIssue::Engine));
        }
        if open && cmd.value("branch").is_some() {
            return Some(Err(SelectionIssue::Branch));
        }
        let duration = operation::timeout()?;
        let color = cmd.path == "ps" && !cmd.flag("json") && settings::color()?;
        let follow = cmd.path == "logs"
            && (cmd.flag("follow")
                || (!cmd.flag("no-follow")
                    && !cmd.flag("no-interactive")
                    && !settings::non_interactive()?
                    && io::stdout().is_terminal()));
        Some(Ok(Self {
            cmd,
            exe,
            project,
            receipt,
            request,
            duration,
            deadline: Instant::now() + duration,
            color,
            follow,
        }))
    }
    // Docker inventory can take seconds. Recheck the checkout and the
    // automatic engine decision before journaling or handing off a client.
    fn still_selected(&self) -> Option<()> {
        if crate::standard::adopted().is_some() {
            if crate::standard::selected(&self.project.root)? != Some(Engine::Compose)
                || config::configured_engine(None)?.is_some()
                || super::super::conflicting_files(&self.project)?
            {
                return None;
            }
        } else {
            self.project.unchanged().then_some(())?;
        }
        (Project::adoption(self.cmd).as_ref() == Some(&self.project)).then_some(())
    }

    fn supported(&self) -> bool {
        let cmd = self.cmd;
        if cmd.path == "open" {
            return true;
        }
        if cmd.path == "run"
            || cmd.path == "exec" && cmd.flag("detach")
            || cmd.path == "up" && !cmd.flag("detach")
            || cmd.path == "logs" && cmd.flag("json")
        {
            return false;
        }
        cmd.only(&[
            "path",
            "project",
            "json",
            "no-interactive",
            "wide",
            "@service",
            "@services",
            "@cmd",
            "workdir",
            "follow",
            "no-follow",
            "tail",
            "detach",
            "wait",
            "use",
            "host-ca-bundle",
            "recover",
        ])
    }
    fn selection<'b>(&self, proof: &'b proof::Proof) -> Answer<Vec<&'b proof::Container>> {
        let names = self
            .cmd
            .values("@service")
            .chain(self.cmd.values("@services"))
            .collect::<Vec<_>>();
        let requested = names.iter().copied().collect::<BTreeSet<_>>();
        if requested.len() != names.len()
            || requested
                .iter()
                .any(|key| !proof.containers.contains_key(*key))
        {
            return Err(INVALID);
        }
        let selected = proof
            .containers
            .values()
            .filter(|c| requested.is_empty() || requested.contains(c.service.as_str()))
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err(INVALID);
        }
        Ok(selected)
    }
    fn report(
        &self,
        store: &Store,
        proof: &proof::Proof,
        selected: &[&proof::Container],
    ) -> Answer<u8> {
        let json = self.cmd.flag("json");
        let wide = self.cmd.flag("wide") && !json;
        let states =
            runtime::read_states(proof, store.signal, wide, Some(self.deadline)).ok_or(INVALID)?;
        let status = |c: &proof::Container| &states[&c.id];
        let mut out = io::stdout().lock();
        if json {
            #[derive(Serialize)]
            struct Entry<'a> {
                service: &'a str,
                status: &'a str,
            }
            #[derive(Serialize)]
            struct Report<'a> {
                owner: &'a str,
                services: Vec<Entry<'a>>,
                #[serde(skip_serializing_if = "Option::is_none")]
                adoption: Option<String>,
            }
            let services = selected
                .iter()
                .map(|c| Entry {
                    service: &c.service,
                    status: &status(c).status,
                })
                .collect();
            serde_json::to_writer(
                &mut out,
                &Report {
                    owner: "legacy-compose",
                    services,
                    adoption: match self.request {
                        Request::Status => Some(binding(&store.current)?),
                        _ => None,
                    },
                },
            )
            .map_err(|_| INVALID)?;
            writeln!(out).map_err(|_| INVALID)?;
        } else {
            crate::compose::retained_table(
                &mut out,
                wide,
                self.color,
                None,
                selected.iter().map(|c| {
                    let row = status(c);
                    (
                        c.service.as_str(),
                        row.status.as_str(),
                        c.name.as_str(),
                        row.exit,
                    )
                }),
            )
            .map_err(|_| INVALID)?;
        }
        Ok(0)
    }

    fn client(&self, store: &Store, active: &Active, container: &proof::Container) -> Answer<u8> {
        let mut docker = tool("docker");
        let cmd = self.cmd;
        docker
            .current_dir(store.root)
            .args(["container", cmd.path.as_str()]);
        match cmd.path.as_str() {
            "exec" => {
                let args = cmd.values("@cmd").collect::<Vec<_>>();
                if args.is_empty() {
                    return Err(INVALID);
                }
                docker.arg("--interactive");
                if io::stdin().is_terminal() {
                    docker.arg("--tty");
                }
                if let Some(dir) = cmd.value("workdir").filter(|s| !s.is_empty()) {
                    docker.args(["--workdir", dir]);
                }
                docker.arg(&container.id).args(args);
            }
            "logs" => {
                if self.follow {
                    docker.arg("--follow");
                }
                if let Some(value) = cmd.value("tail") {
                    let tail = crate::cli::finite_number(value)
                        .filter(|v| *v >= 0. && *v <= 9_007_199_254_740_991. && v.fract() == 0.)
                        .ok_or(INVALID)?;
                    docker.arg("--tail").arg((tail as u64).to_string());
                }
                docker.arg(&container.id);
            }
            _ => return Err(INVALID),
        }
        crate::host::run_client(
            &docker,
            self.exe,
            (!self.follow).then_some(self.duration),
            || {
                self.still_selected()?;
                active.current(store)
            },
        )
        .ok_or(INVALID)
    }

    fn mutate(
        &self,
        store: &mut Store,
        active: &Active,
        proof: &proof::Proof,
        operation: &str,
    ) -> Answer<u8> {
        let selected = self.selection(proof)?;
        if !compiled(&active.plan.candidate) {
            return Err(UNSUPPORTED);
        }
        let ids = selected
            .iter()
            .map(|c| c.id.as_str())
            .collect::<BTreeSet<_>>();
        let pending = Pending {
            generation: store.current.prepared.clone().ok_or(INVALID)?,
            operation: operation.to_owned(),
            services: selected.iter().map(|c| c.service.clone()).collect(),
        };
        if pending.services.len() > 1024 || pending.services.iter().any(|s| s.len() > 128) {
            return Err(INVALID);
        }
        let recover = self.cmd.flag("recover");
        if recover {
            let Some(prior) = store.current.pending.as_ref() else {
                return Err(INVALID);
            };
            let names = prior.services.iter().collect::<BTreeSet<_>>();
            if operation != "stop"
                || prior.generation != pending.generation
                || !matches!(prior.operation.as_str(), "start" | "restart" | "stop")
                || ids.len() != proof.containers.len()
                || names.is_empty()
                || names.len() != prior.services.len()
                || !names
                    .iter()
                    .all(|name| proof.containers.contains_key(*name))
            {
                return Err(INVALID);
            }
        }
        let states =
            runtime::read_states(proof, store.signal, false, Some(self.deadline)).ok_or(INVALID)?;
        if !operation::admissible(&states) {
            return Err(UNSUPPORTED);
        }
        if !recover {
            let mut next = store.current.clone();
            next.pending = Some(pending);
            store
                .save(next, || {
                    self.still_selected()?;
                    active.files()
                })
                .ok_or(CHANGED)?;
        }
        let before = active.observe(store)?;
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or(TIMEOUT)?;
        self.still_selected().ok_or(CHANGED)?;
        let code = operation::invoke(
            store,
            operation,
            before
                .containers
                .values()
                .filter(|c| ids.contains(c.id.as_str())),
            remaining,
        )?;
        let after = active.observe(store)?;
        let completed = runtime::read_states(&after, store.signal, false, Some(self.deadline))
            .ok_or(INVALID)?;
        if code != 0 {
            return Ok(code);
        }
        for id in ids {
            let s = completed.get(id).ok_or(INVALID)?;
            if s.paused
                || s.running != (operation != "stop")
                || s.running != (s.status == "running")
                || !matches!(s.status.as_str(), "running" | "exited" | "created")
            {
                return Err(CHANGED);
            }
        }
        let mut next = store.current.clone();
        next.pending = None;
        store.save(next, || active.files()).ok_or(CHANGED)?;
        Ok(0)
    }
    fn perform(&self, store: &mut Store) -> Answer<u8> {
        self.receipt.unchanged().ok_or(CHANGED)?;
        if let Request::Retained(expected) = self.request
            && binding(&store.current)? != expected
        {
            return Err(CHANGED);
        }
        let cmd = self.cmd;
        let active = Active::load(store, cmd.flag("recover"), self.deadline)?;
        let proof = active.observe(store)?;
        self.still_selected().ok_or(CHANGED)?;
        let code = match cmd.path.as_str() {
            // Adoption formats 1 and 6 retain containers but no route owner.
            // The saved reader checks both the candidate and original resources
            // before refusing. It never falls back to legacy host preferences.
            "open" => return Err(crate::routes::SAVED_INVALID),
            "up" => return self.mutate(store, &active, &proof, "start"),
            "restart" => return self.mutate(store, &active, &proof, "restart"),
            "down" => return self.mutate(store, &active, &proof, "stop"),
            "ps" => self.report(store, &proof, &self.selection(&proof)?)?,
            _ => {
                let selected = self.selection(&proof)?;
                let [one] = selected.as_slice() else {
                    return Err(INVALID);
                };
                self.client(store, &active, one)?
            }
        };
        active.observe(store)?;
        Ok(code)
    }
    fn execute(&self, signal: &AtomicUsize) -> Answer<u8> {
        if self.cmd.value("branch").is_some() {
            return Err(if self.cmd.value("project").is_some() {
                NOT_SUPPORTED
            } else {
                INVALID
            });
        }
        if !self.supported() {
            return Err(NOT_SUPPORTED);
        }
        let mut store =
            Store::open(&self.project.root, journal::Access::Retained, signal).ok_or(INVALID)?;
        let result = self.perform(&mut store);
        store.lease.release().ok_or(INVALID)?;
        result
    }
}
/// Form errors and legacy-only operations are resolved before any adoption
/// lease, receipt repair or Docker query. Adopted --wait uses the retained
/// operation's own terminal state check, not Compose recreation.
fn early(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    let json = cmd.flag("json");
    let usage = |reason| Some(output::usage(json, &cmd.path, reason));
    if cmd.path == "up"
        && cmd
            .value("host-ca-bundle")
            .is_some_and(|v| settings::trim(v).is_empty())
    {
        return usage("--host-ca-bundle must be auto, off or the path of a CA bundle file.");
    }
    if let Some(message) = crate::project::lifecycle_options(cmd, false) {
        return usage(message);
    }
    if cmd.path == "down" && cmd.value("service").is_some()
        || cmd.path == "up" && cmd.flag("always")
    {
        return Some(crate::inputs::legacy_only(json));
    }
    if cmd.flag("offline") || cmd.flag("refresh-images") {
        return usage("--refresh-images and --offline require the native backend.");
    }
    if cmd.path == "logs" && cmd.flag("timestamps") {
        return usage("--timestamps currently requires native --follow.");
    }
    None
}

/// The prepared manifest pins the original Docker IDs. Include the
/// checkout identity, but not mutable operation or publication metadata.
fn binding(receipt: &Receipt) -> Answer<String> {
    use sha2::{Digest, Sha256};
    let generation = receipt.prepared.as_ref().ok_or(INVALID)?;
    let input = serde_json::to_vec(&(&receipt.checkout, generation)).map_err(|_| INVALID)?;
    Ok(format!(
        "{:x}",
        hack_runtime_core::Hex(Sha256::digest(input))
    ))
}

pub(crate) fn service(
    cmd: &Invocation,
    exe: &Path,
    request: Request<'_>,
) -> Option<io::Result<ExitCode>> {
    if cmd.path == "pull" {
        let json = cmd.flag("json");
        return Some(if super::super::input_conflict(cmd)? {
            crate::inputs::conflict(json)
        } else {
            crate::inputs::legacy_only(json)
        });
    }
    let service = match Service::select(cmd, exe, request)? {
        Ok(service) => service,
        Err(issue) => return Some(issue.show(cmd.flag("json"))),
    };
    crate::standard::notice();
    if let Some(result) = early(cmd) {
        return Some(result);
    }
    let signals = QuitSignals::listen().ok()?;
    let result = service.execute(&signals.status);
    if let Some(code) = crate::process::interrupted_exit(&signals.status) {
        return Some(Ok(code));
    }
    let json = cmd.flag("json");
    Some(match result {
        Ok(code) => Ok(ExitCode::from(code)),
        Err(reason) if cmd.path == "open" => output::failure(
            json,
            "E_CONFIG_INVALID",
            if reason == EDITED {
                EDITED
            } else {
                crate::routes::SAVED_INVALID
            },
        ),
        Err(NOT_SUPPORTED) => output::failure(json, "E_NATIVE_PROJECT_UNSUPPORTED", NOT_SUPPORTED),
        Err(_) if Instant::now() >= service.deadline => {
            output::failure(json, "E_STARTUP_TIMEOUT", TIMEOUT)
        }
        Err(message) => output::failure(json, "E_CONFIG_INVALID", message),
    })
}
