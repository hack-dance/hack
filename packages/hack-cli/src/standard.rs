//! Only a standard release carries an identity. An empty identity is a standard
//! build without a bundle. Developer builds and the candidate have distinct
//! selection contracts. A caller cannot change this choice at run time.
use crate::{cli::Invocation, config, inputs::Authored, process::Task, project::Project, settings};
use serde::Deserialize;
use std::{
    env,
    ffi::CString,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicUsize,
    time::Duration,
};

pub(crate) mod candidate;

pub(crate) fn identity() -> Option<&'static str> {
    option_env!("HACK_CLI_STANDARD_NATIVE").filter(|s| *s != "off")
}

/// The CLI dispatches one invocation per process. An automatic choice made for
/// an authored checkout must keep its exact home and executable through launch,
/// including the detached owner's independent preflight.
struct Binding {
    project: Project,
    target: NativeProject,
    reason: &'static str,
    home: PathBuf,
    runtime: Runtime,
}

enum Runtime {
    Compose,
    Adopted([u8; 32]),
    Native(PathBuf),
    // A candidate may refuse a Compose-only operation even when no
    // bundled native executable is installed. Never bind a caller's path.
    NativeRefusal,
}
static BINDING: std::sync::OnceLock<Binding> = std::sync::OnceLock::new();

/// An implicit Native decision stays with the selected input family, even
/// when its Rust handler defers before starting the requested operation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum NativeProject {
    Authored,
    Legacy,
}
impl NativeProject {
    fn supports(self, path: &str) -> bool {
        matches!(path, "ps" | "status" | "logs" | "exec" | "open" | "run")
            || (self == Self::Authored || cfg!(direct_project))
                && matches!(path, "up" | "restart" | "down" | "pull")
    }
}

pub(crate) fn native_project() -> Option<NativeProject> {
    let binding = BINDING.get()?;
    (!matches!(binding.runtime, Runtime::Compose | Runtime::Adopted(_))).then_some(binding.target)
}

pub(crate) fn bound_runtime() -> Option<(&'static Path, &'static Path)> {
    if settings::pending_candidate() {
        return None;
    }
    let selected = BINDING.get()?;
    let Runtime::Native(binary) = &selected.runtime else {
        return None;
    };
    Some((&selected.home, binary))
}

/// Only an explicit --project listing can use a standard engine
/// decision for a registry row. The decision still belongs to the same
/// registration after Docker inventory and after a native read.
pub(crate) fn listing_choice(root: Option<&Path>) -> Option<Option<(&'static str, &'static str)>> {
    let Some(binding) = BINDING.get() else {
        return Some(None);
    };
    if !cfg!(direct_authored) && binding.target != NativeProject::Legacy {
        return None;
    }
    let engine = match selected(root?)?? {
        config::Engine::Native => "native",
        config::Engine::Compose => "compose",
    };
    Some(Some((engine, binding.reason)))
}

/// Reports can describe the decision already made for this invocation
/// without taking another inventory or probing the host again.
pub(crate) fn selection_reason() -> Option<&'static str> {
    BINDING.get().map(|binding| binding.reason)
}

pub(crate) fn selected(root: &Path) -> Option<Option<config::Engine>> {
    let Some(binding) = BINDING.get() else {
        return Some(None);
    };
    if binding.project.root != root
        || !binding.project.unchanged()
        || candidate::inventory_home()? != binding.home
    {
        return None;
    }
    if matches!(binding.runtime, Runtime::Compose | Runtime::Adopted(_)) {
        let project = Project::exact(root, &root.join(".hack"))?;
        return (native_state(&project, &binding.home)? != NativeState::Project)
            .then_some(Some(config::Engine::Compose));
    }
    crate::saved::no_compose_store(root)?;
    Some(Some(config::Engine::Native))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeState {
    Clear,
    Home,
    Project,
}
fn directory(path: &Path) -> Option<bool> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => Some(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        _ => None,
    }
}
fn native_state(project: &Project, home: &Path) -> Option<NativeState> {
    // lstat follows the final link if the configured path ends in "/" or "/.".
    let exists = directory(home.components().as_path())?;
    if project.dir.canonicalize().ok()? != project.dir || !project.unchanged() {
        return None;
    }
    let internal = project.dir.join(".internal");
    if directory(&internal)? {
        for item in std::fs::read_dir(internal).ok()? {
            let name = item
                .ok()?
                .file_name()
                .into_string()
                .ok()?
                .to_ascii_lowercase();
            if name.starts_with("native") && !name.starts_with("native-compose") {
                return exists.then_some(NativeState::Project);
            }
        }
    }
    Some(if exists {
        NativeState::Home
    } else {
        NativeState::Clear
    })
}

type Choice = (&'static str, &'static str);
fn choose(machine: Choice, native: NativeState, compose: bool) -> Option<Choice> {
    if compose {
        return (native != NativeState::Project).then_some(("compose", "compose_data"));
    }
    (machine.0 == "native" || native == NativeState::Clear).then_some(machine)
}

pub(crate) fn authored_choice(
    cmd: &Invocation,
    project: &Project,
    available: bool,
) -> Option<Result<Choice, Refusal>> {
    project_choice(cmd, project, available, crate::compose::authored_evidence)
}

#[derive(Debug)]
pub(crate) enum Refusal {
    Unregistered,
    Recovery,
    CandidateInventory,
    InvalidEngine,
    MissingConfig,
    InvalidVmm,
    ComponentOverride,
    ComposeUnavailable,
    Inventory { eligible: bool },
    Both,
    Home,
    Cancelled(std::process::ExitCode),
}
impl Refusal {
    pub(crate) fn show(self, json: bool) -> std::io::Result<std::process::ExitCode> {
        let detail = match self {
            Self::Unregistered => {
                return crate::output::failure(
                    json,
                    "E_PROJECT_NOT_FOUND",
                    "The selected project is not registered.",
                );
            }
            Self::InvalidVmm => {
                return crate::output::failure(
                    json,
                    "E_CONFIG_INVALID",
                    crate::native::INVALID_VMM,
                );
            }
            Self::ComponentOverride => {
                "Native component overrides require an explicit engine selection."
            }
            Self::MissingConfig => {
                return crate::output::closed(
                    json,
                    "Cannot read the selected native configuration.",
                );
            }
            Self::InvalidEngine => {
                return crate::output::failure(
                    json,
                    "E_CONFIG_INVALID",
                    "runtime.engine must be compose or native.",
                );
            }
            Self::CandidateInventory => {
                return crate::output::failure(
                    json,
                    "E_COMPOSE_FAILED",
                    "Cannot determine whether this project has existing Compose data. Check Docker and the selected project, or select an engine explicitly.",
                );
            }
            Self::ComposeUnavailable => {
                "Native is unavailable or unverified and Docker with Compose v2 is unreachable."
            }
            Self::Recovery => {
                "Native state may need recovery. Hack cannot switch stores automatically."
            }
            Self::Inventory { eligible: true } => {
                "Cannot determine whether this project has existing Compose data."
            }
            Self::Inventory { eligible: false } => {
                "Native is unavailable or unverified. Hack could not verify the selected Docker inventory or Compose v2."
            }
            Self::Both => "Both native and Compose state may exist for this checkout.",
            Self::Home => "Native is unavailable and the existing native home may retain data.",
            Self::Cancelled(code) => return Ok(code),
        };
        crate::output::failure(
            json,
            "E_COMPOSE_FAILED",
            &format!(
                "{detail} Check the selected home and project, or choose runtime.engine explicitly. No engine was started."
            ),
        )
    }
}

pub(crate) fn legacy_choice(
    cmd: &Invocation,
    project: &Project,
    available: bool,
) -> Option<Result<Choice, Refusal>> {
    project_choice(cmd, project, available, crate::compose::evidence)
}

fn project_choice(
    cmd: &Invocation,
    project: &Project,
    available: bool,
    observe: impl FnOnce(&Invocation, &Project, bool, bool) -> Option<Result<bool, Refusal>>,
) -> Option<Result<Choice, Refusal>> {
    let machine = match machine(available)? {
        Ok(choice) => choice,
        Err(error) => return Some(Err(error)),
    };
    let home = settings::native_home()?;
    let Some(state) = native_state(project, &home) else {
        return Some(Err(Refusal::Recovery));
    };
    let eligible = machine.0 == "native";
    if state == NativeState::Project && !eligible {
        return Some(Err(Refusal::Recovery));
    }
    let starting = matches!(cmd.path.as_str(), "up" | "restart" | "run");
    let present = match observe(cmd, project, eligible, starting)? {
        Ok(present) => present,
        Err(error) => return Some(Err(error)),
    };
    if !project.unchanged() || native_state(project, &home) != Some(state) {
        return Some(Err(Refusal::Recovery));
    }
    Some(choose(machine, state, present).ok_or(if present {
        Refusal::Both
    } else {
        Refusal::Home
    }))
}

// Delay the explanation until the Rust handler has accepted this start.
// A request handed back to the compatibility executable prints there.
static NOTICE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
pub(crate) fn notice() {
    let message = match NOTICE.get().copied() {
        Some("compose_data") => "This project has Compose state. Keeping its data on Compose.",
        Some("bundle_missing") => {
            "The matching native bundle is missing or incomplete. Using Compose."
        }
        Some("vm_unavailable") => "This host does not support virtualization. Using Compose.",
        Some("vm_unverified") => "Hack could not verify virtualization support. Using Compose.",
        _ => return,
    };
    crate::output::diagnostic(message);
}

fn scoped_listing(cmd: &Invocation) -> bool {
    cmd.path == "projects"
        && (cmd.flag("json")
            || !(cmd.flag("observe") || cmd.flag("summary") || cmd.flag("timings")))
        && cmd.flag("observe") == cmd.flag("runtime")
        && (cmd.value("project").is_some() || cmd.value("branch").is_some())
        && cmd.only(&[
            "json",
            "observe",
            "runtime",
            "project",
            "branch",
            "details",
            "meta",
            "all",
            "include-global",
            "summary",
            "timings",
            "no-daemon",
            "no-interactive",
        ])
}
fn existing_init(cmd: &Invocation) -> bool {
    cmd.path == "init"
        && Project::select(cmd)
            .is_ok_and(|p| !crate::inputs::absent(&p.dir.join("docker-compose.yml")))
}

// Project selection can fail on conflicting or unreadable inputs.
// Only a verified absence allows the installation's machine default.
pub(crate) fn outside_project(cmd: &Invocation) -> Option<bool> {
    if cmd.value("path").is_some() || cmd.value("project").is_some() {
        return Some(false);
    }
    Some(matches!(
        config::legacy::discover(&env::current_dir().ok()?)?,
        config::legacy::Family::Absent
    ))
}

/// Only a standard installation outside any project may use its machine
/// default instead of a configured or project-bound engine.
pub(crate) fn machine_runtime(cmd: &Invocation, exe: &Path) -> Option<Option<PathBuf>> {
    let Some(identity) = identity() else {
        return Some(None);
    };
    if settings::pending_candidate()
        || BINDING.get().is_some()
        || matches!(
            settings::var("HACK_RUNTIME_BACKEND")?.as_str(),
            "native" | "compose"
        )
        || !outside_project(cmd)?
        || config::configured_engine(None)?.is_some()
    {
        return Some(None);
    }
    let runtime = binary(exe, identity);
    let (choice, _) = machine(runtime.is_some())?.ok()?;
    match choice {
        "native" => Some(Some(runtime?)),
        "compose" => Some(None),
        _ => None,
    }
}

fn profile_without_audit(cmd: &Invocation) -> bool {
    cmd.path == "doctor" && cmd.value("profile").is_some() && !cmd.flag("native-preflight")
}

pub(crate) fn adopted() -> Option<(&'static Project, &'static [u8; 32])> {
    let binding = BINDING.get()?;
    match &binding.runtime {
        Runtime::Adopted(id) => Some((&binding.project, id)),
        _ => None,
    }
}

fn adopted_command(
    cmd: &Invocation,
    exe: &Path,
    identity: &str,
    project: Project,
) -> Option<Result<(), Refusal>> {
    use config::import::adoption::{self, Presence};
    let root = &project.root;
    let Presence::Active(revision) = adoption::presence(root)? else {
        return None;
    };
    if adoption::conflicting_files(&project)? {
        return Some(if config::configured_engine(None)?.is_none() {
            Err(Refusal::Recovery)
        } else {
            Ok(())
        });
    }
    let path = project.dir.join("hack.project.json");
    let Some(text) = crate::inputs::document(&path)? else {
        if !crate::inputs::absent(&project.dir.join("hack.config.json")) {
            return None;
        }
        return Some(Err(Refusal::MissingConfig));
    };
    // A parse error supplies no project settings. It cannot release the
    // saved Compose generation or authorize running the edited input.
    // The service still verifies the published bytes against its receipt.
    let document = hack_config_compiler::read_document(text.as_bytes()).ok();
    match config::checked_engine(document.as_ref())? {
        Err(_) => return Some(Err(Refusal::InvalidEngine)),
        Ok(Some(_)) => return Some(Ok(())),
        Ok(None) => {}
    }
    let (engine, reason) = match authored_choice(cmd, &project, binary(exe, identity).is_some())? {
        Ok(choice) => choice,
        Err(error) => return Some(Err(error)),
    };
    // A published generation is positive evidence for Compose. A change
    // during inventory must not turn that evidence into a new Native start.
    if engine != "compose"
        || !project.unchanged()
        || Project::adoption(cmd).as_ref() != Some(&project)
        || adoption::presence(root) != Some(Presence::Active(revision))
        || crate::inputs::document(&path).flatten().as_ref() != Some(&text)
        || adoption::conflicting_files(&project) != Some(false)
    {
        return Some(Err(Refusal::Recovery));
    }
    remember_notice(cmd, reason)?;
    BINDING
        .set(Binding {
            project,
            target: NativeProject::Authored,
            reason,
            home: settings::native_home()?,
            runtime: Runtime::Adopted(revision),
        })
        .ok()?;
    Some(Ok(()))
}

fn project_command(cmd: &Invocation, exe: &Path, identity: &str) -> Option<Result<(), Refusal>> {
    if matches!(
        cmd.path.as_str(),
        "ps" | "logs" | "open" | "exec" | "run" | "pull" | "up" | "restart" | "down"
    ) && let Some(project) = Project::adoption(cmd)
    {
        return adopted_command(cmd, exe, identity, project);
    }
    let project = match Project::select_bound(cmd)? {
        Ok(p) => p,
        // An unknown listing filter still needs an empty or redacted
        // response. It cannot select the caller's checkout.
        Err(crate::project::Lookup::Missing) if scoped_listing(cmd) => {
            return unbound_transport();
        }
        Err(crate::project::Lookup::Missing) if cmd.path == "ps" => {
            return Some(Err(Refusal::Unregistered));
        }
        Err(_) => return None,
    };
    let start = project.engine_origin(cmd);
    if let Some(input) = Authored::select(&project, start) {
        let doc = hack_config_compiler::read_document(input.text.as_bytes()).ok()?;
        if config::configured_engine(Some(&doc))?.is_some() {
            return input.unchanged().then_some(Ok(()));
        }
        if !(NativeProject::Authored.supports(&cmd.path)
            || cmd.path == "doctor" && cmd.only(&["path", "json", "no-interactive"])
            || profile_without_audit(cmd)
            || cmd.path == "exec-sessions"
            || crate::compose::legacy_commands::requires_compose(&cmd.path)
            || cfg!(direct_authored) && scoped_listing(cmd))
        {
            return None;
        }
        let executable = binary(exe, identity);
        let (engine, reason) = match authored_choice(cmd, &project, executable.is_some())? {
            Ok(choice) => choice,
            Err(error) => return Some(Err(error)),
        };
        if !input.unchanged() || !project.unchanged() {
            return Some(Err(Refusal::Recovery));
        }
        let runtime = if engine == "native" {
            Runtime::Native(executable?)
        } else {
            remember_notice(cmd, reason)?;
            Runtime::Compose
        };
        let selected = Binding {
            project,
            target: NativeProject::Authored,
            reason,
            home: settings::native_home()?,
            runtime,
        };
        BINDING.set(selected).ok()?;
        return Some(Ok(()));
    }
    let doc = crate::compose::Compose::settings(&project, start)?;
    if config::configured_engine(Some(&doc))?.is_none() {
        let (engine, reason) = match legacy_choice(cmd, &project, binary(exe, identity).is_some())?
        {
            Ok(choice) => choice,
            Err(error) => return Some(Err(error)),
        };
        if engine == "native"
            || scoped_listing(cmd)
            || cmd.path == "init"
            || cmd.path == "doctor" && cmd.only(&["path", "json", "no-interactive"])
        {
            if !NativeProject::Legacy.supports(&cmd.path)
                && !(cmd.path == "doctor" && cmd.only(&["path", "json", "no-interactive"]))
                && !profile_without_audit(cmd)
                && !scoped_listing(cmd)
                && cmd.path != "exec-sessions"
                && !crate::compose::legacy_commands::requires_compose(&cmd.path)
                && cmd.path != "init"
            {
                return None;
            }
            BINDING
                .set(Binding {
                    project: project.clone(),
                    target: NativeProject::Legacy,
                    home: settings::native_home()?,
                    reason,
                    runtime: if engine == "native" {
                        Runtime::Native(binary(exe, identity)?)
                    } else {
                        Runtime::Compose
                    },
                })
                .ok()?;
        } else {
            remember_notice(cmd, reason)?;
        }
    }
    project.unchanged().then_some(Ok(()))
}

fn remember_notice(cmd: &Invocation, reason: &'static str) -> Option<()> {
    if matches!(cmd.path.as_str(), "up" | "restart" | "run")
        && !cmd.flag("json")
        && !cmd.flag("plan")
    {
        NOTICE.set(reason).ok()?;
    }
    Some(())
}

/// Decisions without complete evidence stay with the compatibility owner.
/// Only read-only inspection is allowed before ownership is established.
pub(crate) fn prepare(cmd: &Invocation, exe: &Path) -> Option<Result<(), Refusal>> {
    if matches!(
        settings::var("HACK_RUNTIME_BACKEND")?.as_str(),
        "native" | "compose"
    ) {
        return Some(Ok(()));
    }
    if settings::pending_candidate() {
        return candidate::prepare(cmd, exe);
    }
    let Some(identity) = identity() else {
        return Some(Ok(()));
    };
    let path = cmd.path.as_str();
    if path == "doctor" && cmd.only(&["machine", "json", "no-interactive"]) && cmd.flag("machine") {
        return unbound_transport();
    }
    if matches!(path, "global cert" | "global logs" | "global ca")
        || (path == "global status" && cmd.flag("observe"))
        || (path == "projects" && cmd.flag("observe") && !cmd.flag("runtime"))
        || (path == "doctor"
            && (cmd.flag("install-checks")
                || cmd.flag("disk")
                || cmd.flag("machine")
                || cmd.flag("native-preflight")
                || cmd.value("native-cleanup").is_some()
                || cmd.value("native-run-mapping").is_some()
                || cmd.value("only").is_some()
                || cmd.flag("yes")))
        || cmd.value("expect-compose-project").is_some()
    {
        return Some(Ok(()));
    }
    if (path == "exec-sessions" || crate::compose::legacy_commands::requires_compose(path))
        && outside_project(cmd)?
    {
        return unbound_transport();
    }
    // Outside a checkout status resolves the machine once, before
    // inspecting the registry. There is no project to bind here.
    if path == "doctor" && cmd.only(&["path", "json", "no-interactive"]) {
        let start = Project::input_start(cmd)?.canonicalize().ok()?;
        if matches!(
            config::legacy::discover(&start)?,
            config::legacy::Family::Absent
        ) {
            return unbound_transport();
        }
    }
    if path == "status" && outside_project(cmd)? {
        return Some(Ok(()));
    }
    if profile_without_audit(cmd) {
        let start = Project::input_start(cmd)?.canonicalize().ok()?;
        if matches!(
            config::legacy::discover(&start)?,
            config::legacy::Family::Absent
        ) {
            return Some(match config::checked_engine(None)? {
                Err(_) => Err(Refusal::InvalidEngine),
                Ok(Some(_)) => Ok(()),
                Ok(None) => machine(binary(exe, identity).is_some())?.map(|_| ()),
            });
        }
    }
    if scoped_listing(cmd) && cmd.value("project").is_none() {
        if outside_project(cmd)? {
            return unbound_transport();
        }
        // Only a Compose checkout defines an implicit branch filter.
        // Other input families still need their own context resolver.
        Project::branch_context()??;
    }
    if scoped_listing(cmd) || existing_init(cmd) {
        return project_command(cmd, exe, identity);
    }
    if matches!(
        path,
        "up" | "down"
            | "restart"
            | "ps"
            | "run"
            | "exec"
            | "logs"
            | "open"
            | "pull"
            | "status"
            | "doctor"
            | "exec-sessions"
            | "use"
            | "branch"
    ) || path.starts_with("files ")
        || path.starts_with("data ")
    {
        return project_command(cmd, exe, identity);
    }
    if path == "projects" && cmd.value("project").is_none() && cmd.value("branch").is_none() {
        // The listing checks the installed machine once and validates any
        // saved Direct selection against the individual checkout.
        return unbound_transport();
    }
    if path == "projects prune" {
        if config::configured_engine(None)?.is_none() {
            return Some(machine(binary(exe, identity).is_some())?.map(|_| ()));
        }
        return Some(Ok(()));
    }
    if path == "projects" || path.starts_with("projects ") {
        return None;
    }
    Some(Ok(()))
}

const PROGRAMS: &[&str] = &[
    "hack-native",
    "hack-relay-guest",
    "hack-storage-root-witness",
    "hack-vmm",
    "hack-image-store",
    "hack-vm-agent",
];
const DATA: &[&str] = &[
    "native-storage-tool.json",
    "provider-pins.json",
    "libkrun.dylib",
    "libkrunfw.5.dylib",
    "storage-template.ext4.zst",
    "overlay-template.ext4.zst",
    "agent-rootfs.tar.gz",
    "SHA256SUMS",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Manifest {
    version: u8,
    kind: String,
    platform: String,
    architecture: String,
    file: String,
    bytes: u64,
    source_revision: String,
    sha256: String,
}

fn hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn matches_identity(root: &Path, expected: &str) -> Option<()> {
    let manifest: Manifest = serde_json::from_slice(
        &settings::read_regular(&root.join("native-storage-tool.json"), 4096).ok()?,
    )
    .ok()?;
    let sums = settings::read_regular(&root.join("SHA256SUMS"), 128).ok()?;
    let guest = std::str::from_utf8(&sums)
        .ok()?
        .strip_suffix("  hack-vm-agent\n")?;
    (manifest.version == 1
        && manifest.kind == "native-storage-root-witness"
        && manifest.platform == "linux"
        && manifest.architecture == "arm64"
        && manifest.file == "hack-storage-root-witness"
        && (64..=2 * 1024 * 1024).contains(&manifest.bytes)
        && hex(&manifest.source_revision, 40)
        && hex(&manifest.sha256, 64)
        && hex(guest, 64)
        && format!("{}:{}:{guest}", manifest.source_revision, manifest.sha256) == expected)
        .then_some(())
}

fn release_binary(root: &Path, expected: &str, requested: &str) -> Option<PathBuf> {
    if expected.is_empty() || !root.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let path = root.join("hack-native");
    if !requested.is_empty() && requested.as_bytes() != path.as_os_str().as_bytes() {
        return None;
    }
    for name in PROGRAMS.iter().chain(DATA) {
        let file = root.join(name);
        let stat = file.symlink_metadata().ok()?;
        if !stat.is_file() || stat.len() == 0 {
            return None;
        }
        let name_c = CString::new(file.as_os_str().as_bytes()).ok()?;
        let mode = if PROGRAMS.contains(name) {
            libc::R_OK | libc::X_OK
        } else {
            libc::R_OK
        };
        // SAFETY: name_c is an owned NUL-terminated path alive for this call.
        if unsafe { libc::access(name_c.as_ptr(), mode) } != 0 {
            return None;
        }
    }
    matches_identity(root, expected)?;
    Some(path)
}

pub(crate) fn binary(exe: &Path, identity: &str) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let assets = match env::var_os("HACK_ASSETS_DIR") {
        Some(path) if !path.is_empty() => {
            if !Path::new(&path).is_absolute() {
                return None;
            }
            settings::absolute(Path::new(&path))?
        }
        _ if dir.ends_with("bin") && !crate::launcher::archive_entry(exe) => {
            dir.parent()?.join("assets")
        }
        _ => dir.join("assets"),
    };
    release_binary(
        &assets.join("native"),
        identity,
        &settings::var("HACK_NATIVE_BINARY")?,
    )
}

fn hypervisor() -> Option<bool> {
    let mut check = Command::new("/usr/sbin/sysctl");
    check
        .env_clear()
        .env("LC_ALL", "C")
        .args(["-n", "kern.hv_support"]);
    let reply = Task::capture_bounded(
        &mut check,
        &[],
        &AtomicUsize::new(0),
        Duration::from_secs(1),
        64,
        256,
    )
    .ok()?;
    if !reply.status.success() || !reply.stderr.is_empty() {
        return None;
    }
    match settings::trim(std::str::from_utf8(&reply.stdout).ok()?) {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    }
}

fn classify(available: bool, probe: impl FnOnce() -> Option<bool>) -> (&'static str, &'static str) {
    if !available {
        return ("compose", "bundle_missing");
    }
    match probe() {
        Some(true) => ("native", "eligible"),
        Some(false) => ("compose", "vm_unavailable"),
        None => ("compose", "vm_unverified"),
    }
}

fn transport() -> Result<(), Refusal> {
    if !crate::native::default_vmm() {
        return Err(Refusal::InvalidVmm);
    }
    if crate::native::component_override() {
        return Err(Refusal::ComponentOverride);
    }
    Ok(())
}

fn unbound_transport() -> Option<Result<(), Refusal>> {
    if config::configured_engine(None)?.is_some() {
        return Some(Ok(()));
    }
    settings::native_home()?;
    Some(transport())
}

pub(crate) fn machine(available: bool) -> Option<Result<Choice, Refusal>> {
    settings::native_home()?;
    Some(transport().map(|()| classify(available, hypervisor)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };
    #[test]
    fn bound_native_never_retries_a_deferred_pull_with_compose() {
        // The binding lives for one process. Exercise actual dispatch with a
        // missing runtime and a Compose stand-in that would accept the pull.
        const CASE: &str = "HACK_TEST_BOUND_PULL";
        if env::var_os(CASE).is_none() {
            let (_scratch, project, home) = crate::saved::direct::tests::fixture();
            fs::write(project.dir.join("hack.config.json"), r#"{"name":"lab"}"#).unwrap();
            fs::write(
                project.dir.join("docker-compose.yml"),
                "services:\n  app: {image: example/web:1}\n",
            )
            .unwrap();
            let docker = home.join("docker");
            fs::write(&docker,b"#!/bin/sh\ncase \"$1\" in compose) echo dispatched >> \"$HOME/calls\";; *) exit 19;; esac\n").unwrap();
            fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
            let result = Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "standard::tests::bound_native_never_retries_a_deferred_pull_with_compose",
                    "--test-threads=1",
                ])
                .env_clear()
                .env("HOME", &home)
                .env("TMPDIR", &home)
                .env(
                    "PATH",
                    env::join_paths(
                        std::iter::once(home.clone()).chain(env::split_paths("/usr/bin:/bin")),
                    )
                    .unwrap(),
                )
                .env(CASE, "yes")
                .current_dir(project.root)
                .output()
                .unwrap();
            assert!(
                result.status.success()
                    && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
                "{result:?}"
            );
            assert_eq!(
                fs::read_to_string(home.join("calls")).unwrap(),
                "dispatched\n"
            );
            return;
        }

        let cmd = crate::cli::CLI
            .parse(&["pull", "--json"].map(Into::into))
            .unwrap();
        let project = Project::select_bound(&cmd).unwrap().unwrap();
        let exe = env::current_exe().unwrap();
        let dispatch = || crate::dispatch_selected(&cmd, &exe, crate::tui::Request::Public);
        assert_eq!(
            dispatch().unwrap().unwrap(),
            std::process::ExitCode::SUCCESS
        );
        let home = settings::native_home().unwrap();
        BINDING
            .set(Binding {
                project,
                target: NativeProject::Legacy,
                runtime: Runtime::Native(home.join("missing")),
                reason: "eligible",
                home,
            })
            .ok()
            .unwrap();
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            assert!(dispatch().is_none());
        } else {
            // Other hosts can refuse Native locally. Neither outcome
            // permits another Compose invocation.
            assert_eq!(
                dispatch().unwrap().unwrap(),
                std::process::ExitCode::FAILURE
            );
        }
    }

    #[test]
    fn implicit_native_selection_keeps_project_commands_in_their_input_family() {
        for target in [NativeProject::Legacy, NativeProject::Authored] {
            for command in ["ps", "status", "logs", "exec", "open", "run"] {
                assert!(target.supports(command), "{target:?} {command}");
            }
            for command in ["up", "restart", "down", "pull"] {
                assert_eq!(
                    target.supports(command),
                    target == NativeProject::Authored || cfg!(direct_project),
                    "{target:?} {command}"
                );
            }
            for command in ["files cat", "doctor", "projects", "use"] {
                assert!(!target.supports(command));
            }
        }
    }

    #[test]
    fn only_scoped_live_listing_uses_a_project_engine() {
        let matches = |args: &[&str]| {
            let cmd = crate::cli::CLI
                .parse(&args.iter().map(|s| (*s).into()).collect::<Vec<_>>())
                .unwrap();
            scoped_listing(&cmd)
        };
        assert!(matches(&[
            "projects",
            "--observe",
            "--json",
            "--runtime",
            "--project",
            "demo",
            "--summary"
        ]));
        assert!(!matches(&[
            "projects",
            "--observe",
            "--json",
            "--project",
            "demo"
        ]));
        assert!(!matches(&["projects", "--observe", "--json", "--runtime"]));
        assert!(matches(&[
            "projects",
            "--observe",
            "--json",
            "--runtime",
            "--project",
            "demo",
            "--branch",
            "topic"
        ]));
        assert!(matches(&["projects", "--json", "--project", "demo"]));
        assert!(matches(&["projects", "--json", "--branch", "qa"]));
        assert!(!matches(&[
            "projects",
            "--json",
            "--branch",
            "qa",
            "--observe"
        ]));
        assert!(matches(&["projects", "--project", "demo"]));
        assert!(matches(&["projects", "--project", "demo", "--details"]));
        assert!(!matches(&["projects", "--project", "demo", "--summary"]));
        assert!(!matches(&[
            "projects",
            "--project",
            "demo",
            "--observe",
            "--runtime"
        ]));
        assert!(!matches(&[
            "projects",
            "--json",
            "--runtime",
            "--project",
            "demo"
        ]));
    }

    #[test]
    fn implicit_selection_never_switches_existing_or_ambiguous_stores() {
        let native = ("native", "eligible");
        let fallback = ("compose", "bundle_missing");
        for machine in [native, fallback] {
            for state in [NativeState::Clear, NativeState::Home] {
                assert_eq!(
                    choose(machine, state, true),
                    Some(("compose", "compose_data"))
                );
            }
            assert!(choose(machine, NativeState::Project, true).is_none());
            assert_eq!(choose(machine, NativeState::Clear, false), Some(machine));
        }
        for state in [NativeState::Home, NativeState::Project] {
            assert!(choose(fallback, state, false).is_none());
            assert_eq!(choose(native, state, false), Some(native));
        }
    }

    #[test]
    fn only_verified_directories_contribute_native_state() {
        let root = env::temp_dir().join(crate::process::uuid().unwrap());
        let dir = root.join(".hack");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("hack.project.json"), "{}").unwrap();
        let project =
            Project::exact(&root.canonicalize().unwrap(), &dir.canonicalize().unwrap()).unwrap();
        let internal = dir.join(".internal");
        let home = root.join("native");
        assert_eq!(native_state(&project, &home), Some(NativeState::Clear));
        fs::create_dir(&internal).unwrap();
        fs::write(internal.join("Native-Compose-v1"), "").unwrap();
        assert_eq!(native_state(&project, &home), Some(NativeState::Clear));
        fs::write(internal.join("Native-Receipt"), "").unwrap();
        assert_eq!(native_state(&project, &home), None);
        symlink(&internal, &home).unwrap();
        for suffix in ["", "/", "/.", "/./"] {
            let path = std::path::PathBuf::from(format!("{}{suffix}", home.display()));
            assert_eq!(native_state(&project, &path), None);
        }
        fs::remove_file(&home).unwrap();
        fs::create_dir(&home).unwrap();
        assert_eq!(native_state(&project, &home), Some(NativeState::Project));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unavailable_bundle_does_not_probe_the_host() {
        assert_eq!(classify(false, || panic!()), ("compose", "bundle_missing"));
        assert_eq!(classify(true, || None), ("compose", "vm_unverified"));
        assert_eq!(
            classify(true, || Some(false)),
            ("compose", "vm_unavailable")
        );
        assert_eq!(classify(true, || Some(true)), ("native", "eligible"));
    }
    #[test]
    fn release_identity_binds_witness_and_guest_to_complete_installation() {
        let base = env::temp_dir().join(crate::process::uuid().unwrap());
        fs::create_dir(&base).unwrap();
        let root = base.as_path();
        for file in PROGRAMS.iter().chain(DATA) {
            fs::write(root.join(file), "fixture").unwrap();
            fs::set_permissions(root.join(file), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let rev = "a".repeat(40);
        let witness = "b".repeat(64);
        let guest = "c".repeat(64);
        let expected = format!("{rev}:{witness}:{guest}");
        let manifest = serde_json::json!({"version":1,"kind":"native-storage-root-witness","platform":"linux",
            "architecture":"arm64","file":"hack-storage-root-witness","bytes":64,"sourceRevision":rev,"sha256":witness});
        fs::write(root.join("native-storage-tool.json"), manifest.to_string()).unwrap();
        fs::write(root.join("SHA256SUMS"), format!("{guest}  hack-vm-agent\n")).unwrap();
        let valid = || release_binary(root, &expected, "");
        assert_eq!(valid(), Some(root.join("hack-native")));
        assert_eq!(release_binary(root, &expected, "/other"), None);
        assert_eq!(release_binary(root, "", ""), None);
        for old in [rev, witness, guest] {
            assert_eq!(
                release_binary(root, &expected.replace(&old, &"d".repeat(old.len())), ""),
                None
            );
        }
        let agent = root.join("hack-vm-agent");
        fs::remove_file(&agent).unwrap();
        assert!(valid().is_none());
        symlink(root.join("hack-native"), &agent).unwrap();
        assert!(valid().is_none());
        fs::remove_dir_all(root).unwrap();
    }
}
