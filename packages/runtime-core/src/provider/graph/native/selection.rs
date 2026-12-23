//! Exact native authored input selection for an explicit candidate/project namespace.
//! No authored parsing, credential acquisition, Git commands or provider mutation.
use crate::{
    Candidate, CandidateError,
    project::native,
    provider::{native_input, private_deadline::Deadline},
};
use hack_config_compiler::environment::{EnvMetadata, EnvPlanRequest};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, Metadata, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Instant,
};

mod direct;
pub(in crate::provider) use direct::DirectRun;
mod hooks;
mod linked;
pub use linked::DirectLocal;

const LIMIT: usize = 1024 * 1024;

fn refused() -> CandidateError {
    CandidateError::new(
        "native_graph_selection",
        "Native execution requires an exact unchanged native input family in unredirected directories and verified worktree links for primary inheritance. Values omitted.",
    )
}

#[derive(Clone, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
}
impl Identity {
    fn of(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}
#[derive(Clone, PartialEq, Eq)]
struct Content {
    identity: Identity,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    mode: u32,
    links: u64,
}
impl Content {
    fn of(metadata: &Metadata) -> Self {
        Self {
            identity: Identity::of(metadata),
            size: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            mode: metadata.mode(),
            links: metadata.nlink(),
        }
    }
}
#[derive(Clone, PartialEq, Eq)]
struct Document {
    content: Content,
    digest: [u8; 32],
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum SourceKind {
    NativeGraphSource,
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Overlay {
    #[default]
    Inherit,
    Base,
    Named(String),
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceInput {
    version: u32,
    kind: SourceKind,
    project: PathBuf,
    #[serde(default)]
    branch: Option<String>,
    run: String,
    #[serde(default)]
    profiles: Vec<String>,
    #[serde(default)]
    overlay: Overlay,
    env_metadata: EnvMetadata,
    #[serde(default)]
    hook_permit: Option<hooks::Pin>,
    /// The frontend takes an HTTPS lease for the project's one route, so the
    /// owner may admit and publish it. Ordinary sources and finite-hook
    /// sources (version 3) only; a host-process source (version 5) refuses it.
    #[serde(default)]
    publish_route: bool,
    /// The machine's routing domain the frontend acquired, so this review
    /// resolves the same hostnames as the frontend's own. Accepted on the
    /// same sources as `publish_route`.
    #[serde(default)]
    global_domain: Option<String>,
    /// Authored image references the frontend resolved, each to the content
    /// ID it found or pulled (HACK-3008). Accepted on every source version;
    /// absent or empty, selection is exactly what it was without the field.
    #[serde(default)]
    image_pins: native::ImagePins,
}
/// Tagged public native-source selection, with no Compose or private-value fields.
pub struct Source {
    path: PathBuf,
    snapshot: Document,
    input: SourceInput,
    hooks: Option<hooks::Permit>,
}
impl Source {
    /// Read a stable, bounded, unaliased regular envelope; authored selection remains compiler-owned.
    pub fn read(path: &Path) -> Result<Self, CandidateError> {
        Self::read_kind(path, None)
    }
    /// Explicit frontend action only; ordinary plan/run/serve never admit host intent.
    pub fn read_frontend(path: &Path, execution: bool) -> Result<Self, CandidateError> {
        Self::read_kind(path, Some(execution))
    }
    fn read_kind(path: &Path, execution: Option<bool>) -> Result<Self, CandidateError> {
        if !path.is_absolute() {
            return Err(refused());
        }
        let (snapshot, text) = document(path, true)?;
        let text = text.ok_or_else(refused)?;
        let raw: serde_json::Value = serde_json::from_str(&text).map_err(|_| refused())?;
        let input: SourceInput = serde_json::from_str(&text).map_err(|_| refused())?;
        if !(if execution.is_some() {
            [3, 5].contains(&input.version)
        } else {
            input.version == 2
        }) || (execution.is_none() && raw.get("hook_permit").is_some())
            // HACK-2947: a finite-hook source may carry the route fields; a
            // host-process source still may not.
            || (execution.is_some()
                && input.version != 3
                && (input.publish_route || input.global_domain.is_some()))
            || input
                .global_domain
                .as_ref()
                .is_some_and(|domain| domain.is_empty() || domain.len() > 253)
            || !native::valid_image_pins(&input.image_pins)
            || !matches!(input.kind, SourceKind::NativeGraphSource)
            || !super::hex(&input.run, 32)
        {
            return Err(refused());
        }
        let hooks = execution
            .map(|execution| hooks::Permit::read(path, &input, execution))
            .transpose()?;
        Ok(Self {
            hooks,
            path: path.into(),
            snapshot: snapshot.ok_or_else(refused)?,
            input,
        })
    }
    pub fn run_id(&self) -> &str {
        &self.input.run
    }
    /// Retain the envelope snapshot alongside compiler-owned authored selection and deadline.
    pub fn select(
        self,
        candidate: &Candidate,
        deadline: Instant,
    ) -> Result<Selected, CandidateError> {
        let explicit_overlay = match self.input.overlay {
            Overlay::Inherit => None,
            Overlay::Base => Some(None),
            Overlay::Named(name) => Some(Some(name)),
        };
        let mut selected = select_frontend(
            candidate,
            Options {
                project: &self.input.project,
                branch: self.input.branch.as_deref(),
                run: &self.input.run,
                profiles: &self.input.profiles,
                explicit_overlay,
                metadata: self.input.env_metadata,
                deadline,
                publish_route: self.input.publish_route,
                global_domain: self.input.global_domain.as_deref(),
            },
            self.hooks,
            &self.input.image_pins,
        )?;
        selected.source = Some((self.path, self.snapshot));
        selected.assert_fresh(candidate)?;
        Ok(selected)
    }
}

fn directory(path: &Path) -> Result<Identity, CandidateError> {
    let metadata = fs::symlink_metadata(path).map_err(|_| refused())?;
    if !metadata.is_dir() || path.canonicalize().map_err(|_| refused())? != path {
        return Err(refused());
    }
    Ok(Identity::of(&metadata))
}
fn optional_metadata(path: &Path) -> Result<Option<Metadata>, CandidateError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(refused()),
    }
}
/// The earlier native project file name, still accepted.
const NATIVE_PROJECT_FILE: &str = ".hack/hack.project.json";
/// The single project file; native only when its JSON object has an own
/// `schema_version` key, otherwise it is the legacy file and refuses.
const NATIVE_CONFIG_FILE: &str = ".hack/hack.config.json";

/// Verify an exact native input family and return the native project file
/// (relative to `root`). Exactly one native file may exist. Any legacy input
/// refuses, including a `.hack/hack.config.json` without `schema_version`; a
/// candidate `hack.config.json` is read through the same strict `document`
/// boundary as the project file.
fn family(root: &Path) -> Result<&'static str, CandidateError> {
    directory(root)?;
    directory(&root.join(".hack"))?;
    if optional_metadata(&root.join(".dev"))?.is_some() {
        directory(&root.join(".dev"))?;
    }
    for (dirname, filenames) in [
        (".hack", &["docker-compose.yml", "hack.toml"][..]),
        (
            ".dev",
            &["docker-compose.yml", "hack.config.json", "hack.toml"][..],
        ),
    ] {
        for filename in filenames {
            if optional_metadata(&root.join(dirname).join(filename))?.is_some() {
                return Err(refused());
            }
        }
    }
    let project = optional_metadata(&root.join(NATIVE_PROJECT_FILE))?.is_some();
    if optional_metadata(&root.join(NATIVE_CONFIG_FILE))?.is_none() {
        return Ok(NATIVE_PROJECT_FILE);
    }
    if project {
        // A native or legacy hack.config.json beside hack.project.json conflicts.
        return Err(refused());
    }
    let (_, text) = document(&root.join(NATIVE_CONFIG_FILE), true)?;
    if native_config_marked(text.as_deref().unwrap_or_default()) {
        Ok(NATIVE_CONFIG_FILE)
    } else {
        Err(refused())
    }
}
/// Whether a `hack.config.json` text is the native format: a JSON object with
/// an own `schema_version` key. Invalid JSON or any other shape is legacy.
fn native_config_marked(text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|value| {
            value
                .as_object()
                .map(|object| object.contains_key("schema_version"))
        })
        .unwrap_or(false)
}
fn document(
    path: &Path,
    required: bool,
) -> Result<(Option<Document>, Option<String>), CandidateError> {
    let Some(observed) = optional_metadata(path)? else {
        return if required {
            Err(refused())
        } else {
            Ok((None, None))
        };
    };
    if !observed.is_file()
        || observed.len() == 0
        || observed.len() > LIMIT as u64
        || observed.nlink() != 1
        || observed.mode() & 0o444 == 0
    {
        return Err(refused());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| refused())?;
    let before = file.metadata().map_err(|_| refused())?;
    let content = Content::of(&before);
    if !before.is_file() || content != Content::of(&observed) {
        return Err(refused());
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| refused())?;
    let after = file.metadata().map_err(|_| refused())?;
    let current = fs::symlink_metadata(path).map_err(|_| refused())?;
    if bytes.len() as u64 != before.len()
        || content != Content::of(&after)
        || !current.is_file()
        || content != Content::of(&current)
    {
        return Err(refused());
    }
    let digest = Sha256::digest(&bytes).into();
    let text = String::from_utf8(bytes).map_err(|_| refused())?;
    Ok((Some(Document { content, digest }), Some(text)))
}

#[derive(Clone, PartialEq, Eq)]
enum GitMarker {
    Absent,
    Directory(Identity),
    Linked(Content),
}
fn git_marker(root: &Path) -> Result<GitMarker, CandidateError> {
    let path = root.join(".git");
    match optional_metadata(&path)? {
        None => Ok(GitMarker::Absent),
        Some(metadata) if metadata.is_dir() => Ok(GitMarker::Directory(directory(&path)?)),
        Some(metadata)
            if metadata.is_file() && metadata.nlink() == 1 && metadata.len() <= LIMIT as u64 =>
        {
            Ok(GitMarker::Linked(Content::of(&metadata)))
        }
        Some(_) => Err(refused()),
    }
}

struct Bounded(Vec<u8>);
impl Write for Bounded {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self
            .0
            .len()
            .checked_add(bytes.len())
            .is_none_or(|n| n > hack_config_compiler::local::MAX_REQUEST_BYTES)
        {
            return Err(std::io::Error::other("native request budget"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub struct Options<'a> {
    /// Exact absolute project root; no ancestor discovery or legacy fallback.
    pub project: &'a Path,
    pub branch: Option<&'a str>,
    pub run: &'a str,
    pub profiles: &'a [String],
    pub explicit_overlay: Option<Option<String>>,
    /// Public metadata acquired by its existing managed-env owner; never private values.
    pub metadata: EnvMetadata,
    /// Original ingress deadline, before authored selection and private preparation.
    pub deadline: Instant,
    /// Admit the project's one supported route; the caller's owner publishes it
    /// before reporting ready. A pool process permit cannot publish it.
    pub publish_route: bool,
    /// The global routing domain for the compiler request; the compiler
    /// validates it. `None` leaves the project's own domain or the default.
    pub global_domain: Option<&'a str>,
}

/// Opaque, ephemeral authored selection. No Debug/Serialize or raw request getter.
pub struct Selected {
    direct_hooks: Option<direct::Pin>,
    processes: Option<direct::Ready>,
    pub(super) project_source: Option<super::source::Selection>,
    publish_route: bool,
    source: Option<(PathBuf, Document)>,
    hooks: Option<hooks::Permit>,
    candidate_root: PathBuf,
    root: PathBuf,
    branch: Option<String>,
    root_identity: Identity,
    hack_identity: Identity,
    project_file: &'static str,
    project: Document,
    local: Option<Document>,
    git: GitMarker,
    primary: Option<linked::Pin>,
    request: Vec<u8>,
    profiles: Vec<String>,
    review: native_input::Review,
    /// The review of the authored files before any image pin: what a fresh
    /// compile at preparation must reproduce. Equal to `review` without pins.
    authored_review: native_input::Review,
    /// The caller's image pins, applied again to the freshly prepared inputs.
    image_pins: native::ImagePins,
    deadline: Deadline,
}
/// Value-free authored input fence retained by the live owner for read-only control.
/// Its lifetime is the owner lifetime; this does not renew a startup deadline.
pub(super) struct ReadPin {
    hooks: Option<hooks::Permit>,
    source: Option<(PathBuf, Document)>,
    candidate_root: PathBuf,
    root: PathBuf,
    branch: Option<String>,
    root_identity: Identity,
    hack_identity: Identity,
    project_file: &'static str,
    project: Document,
    local: Option<Document>,
    git: GitMarker,
    primary: Option<linked::Pin>,
    review: native_input::Review,
}
impl ReadPin {
    pub(super) fn verify(&self, candidate: &Candidate) -> Result<(), CandidateError> {
        if let Some((path, snapshot)) = &self.source {
            if document(path, true)?.0.as_ref() != Some(snapshot) {
                return Err(refused());
            }
        }
        if family(&self.root)? != self.project_file {
            return Err(refused());
        }
        let workspace = candidate
            .plan_with_branch(&self.root, self.branch.as_deref())
            .map_err(|_| refused())?;
        if candidate.state_root != self.candidate_root
            || workspace.source != self.root
            || workspace.namespace != self.review.scope().namespace
            || directory(&self.root)? != self.root_identity
            || directory(&self.root.join(".hack"))? != self.hack_identity
            // The authored inputs are pinned by their bytes (HACK-2927): an
            // editor's rename-over save of identical bytes keeps the live
            // selection, and any changed byte still refuses. The private
            // source and hook permits above stay pinned by identity.
            || document(&self.root.join(self.project_file), true)?
                .0
                .map(|document| document.digest)
                != Some(self.project.digest)
            || document(&self.root.join(".hack/hack.local.json"), false)?
                .0
                .map(|document| document.digest)
                != self.local.as_ref().map(|document| document.digest)
            || git_marker(&self.root)? != self.git
        {
            return Err(refused());
        }
        if family(&self.root)? != self.project_file {
            return Err(refused());
        }
        if directory(&self.root)? != self.root_identity
            || directory(&self.root.join(".hack"))? != self.hack_identity
        {
            return Err(refused());
        }
        if let Some(primary) = &self.primary {
            primary.verify(&self.root)?;
        }
        if let Some(hooks) = &self.hooks {
            hooks.verify()?;
        }
        Ok(())
    }
}
impl Selected {
    fn read_pin(&self) -> ReadPin {
        ReadPin {
            hooks: self.hooks.clone(),
            source: self.source.clone(),
            candidate_root: self.candidate_root.clone(),
            root: self.root.clone(),
            branch: self.branch.clone(),
            root_identity: self.root_identity.clone(),
            hack_identity: self.hack_identity.clone(),
            project_file: self.project_file,
            project: self.project.clone(),
            local: self.local.clone(),
            git: self.git.clone(),
            primary: self.primary.clone(),
            review: self.review.clone(),
        }
    }
    pub fn review(&self) -> &native_input::Review {
        &self.review
    }
    pub fn project_root(&self) -> &Path {
        &self.root
    }
    pub fn remaining(&self) -> Result<Instant, CandidateError> {
        self.deadline.to_instant()
    }
    /// Shorten the existing ingress deadline after bounded private descriptor consumption.
    /// A later supplied deadline cannot renew this selection.
    pub fn restrict_deadline(&mut self, deadline: Instant) -> Result<(), CandidateError> {
        self.deadline = Deadline::from_instant(self.remaining()?.min(deadline))?;
        Ok(())
    }
    /// Read-only recheck; no atomic multi-file snapshot or editor exclusion is claimed.
    pub fn assert_fresh(&self, candidate: &Candidate) -> Result<(), CandidateError> {
        self.remaining()?;
        if let Some(source) = &self.project_source {
            source.verify()?;
        }
        if let Some(processes) = &self.processes {
            processes.check()?;
        }
        if let Some(expected) = &self.direct_hooks
            && &direct::Pin::capture(&self.root, self.branch.as_deref())? != expected
        {
            return Err(refused());
        }
        self.read_pin().verify(candidate)?;
        self.remaining()?;
        Ok(())
    }
    /// Fresh compile plus private preparation. This does not stage a guest or grant ownership.
    pub fn prepare(
        self,
        candidate: &Candidate,
        values: &native::ManagedValues,
    ) -> Result<Prepared, CandidateError> {
        self.assert_fresh(candidate)?;
        let options = native_input::PrepareOptions {
            compile: native::CompileOptions {
                request: &self.request,
                profiles: &self.profiles,
                managed_values: values,
            },
            scope: self.authored_review.scope(),
            expected_review: &self.authored_review,
            deadline: self.remaining()?,
        };
        let prepared = if let Some(hooks) = &self.hooks {
            if self.publish_route {
                native_input::prepare_frontend_routed(
                    options,
                    &hooks.capability(),
                    &native::RoutePermit::publishing_owner(),
                )?
            } else {
                native_input::prepare_frontend(options, &hooks.capability())?
            }
        } else if self.publish_route {
            native_input::prepare_routed(options, &native::RoutePermit::publishing_owner())?
        } else {
            native_input::prepare(options)?
        };
        // HACK-3008: the fresh inputs run the same content IDs the review was
        // made with, or preparation is stale.
        let prepared = prepared.pin_images(&self.image_pins, &self.review)?;
        self.assert_fresh(candidate)?;
        Ok(Prepared {
            selected: self,
            prepared,
        })
    }
}
/// Selected authored input and private preparation share the original deadline.
pub struct Prepared {
    selected: Selected,
    prepared: native_input::Prepared,
}
impl Prepared {
    #[cfg(target_os = "macos")]
    pub(super) fn read_pin(&self) -> ReadPin {
        self.selected.read_pin()
    }
    pub fn assert_fresh(&self, candidate: &Candidate) -> Result<(), CandidateError> {
        self.selected.assert_fresh(candidate)?;
        self.prepared.remaining()?;
        Ok(())
    }
    pub fn input(&self) -> &native_input::Prepared {
        &self.prepared
    }
    pub fn remaining(&self) -> Result<Instant, CandidateError> {
        self.prepared.remaining()
    }
    /// Transfer the live selection capability along with private preparation;
    /// consumers must keep checking selection/deadline before effects.
    pub fn into_parts(
        self,
        candidate: &Candidate,
    ) -> Result<(Selected, native_input::Prepared), CandidateError> {
        self.assert_fresh(candidate)?;
        Ok((self.selected, self.prepared))
    }
}

pub fn select(candidate: &Candidate, options: Options<'_>) -> Result<Selected, CandidateError> {
    select_frontend(candidate, options, None, &native::ImagePins::new())
}
fn select_frontend(
    candidate: &Candidate,
    options: Options<'_>,
    hooks: Option<hooks::Permit>,
    image_pins: &native::ImagePins,
) -> Result<Selected, CandidateError> {
    preview_frontend(candidate, options, hooks, None)?.resolve(candidate, image_pins)
}

/// An authored graph whose references have been admitted but not yet
/// resolved. It cannot prepare private values, reserve a run or start it.
/// Both the launcher and its detached worker bind the returned image IDs
/// to this same review before the worker publishes any startup intent.
pub struct Preview {
    direct: bool,
    selected: Selected,
    inputs: native::NativeInputs,
}
impl Preview {
    pub fn authored_review(&self) -> &native_input::Review {
        &self.selected.authored_review
    }
    pub fn assert_fresh(&self, candidate: &Candidate) -> Result<(), CandidateError> {
        self.selected.assert_fresh(candidate)
    }
    /// Direct VM resolves OCI tags itself. Keep the reviewed checkout and
    /// compiler identity pinned without admitting pool image IDs as tags.
    pub(in crate::provider) fn compile_direct(
        self,
        candidate: &Candidate,
        values: &native::ManagedValues,
        launch: Option<DirectRun<'_>>,
    ) -> Result<(Selected, native::NativeInputs), CandidateError> {
        let mut selected = self.selected;
        selected.assert_fresh(candidate)?;
        if !self.direct || selected.hooks.is_some() || !selected.image_pins.is_empty() {
            return Err(refused());
        }
        let hook = if self.inputs.host.is_some() {
            selected.direct_hooks = Some(direct::Pin::capture(
                &selected.root,
                selected.branch.as_deref(),
            )?);
            let names = self
                .inputs
                .host
                .as_ref()
                .filter(|host| !host.processes.is_empty())
                .map(|host| host.processes.keys().cloned().collect::<Vec<_>>());
            if names.is_some()
                && let Some(launch) = launch
            {
                selected.processes = Some(direct::Ready::capture(
                    candidate,
                    &selected.root,
                    selected.branch.as_deref(),
                    launch,
                )?);
            }
            Some(native::FrontendHooks::direct(
                &selected.review.compiler_identity().semantic_hash,
                names,
            ))
        } else {
            None
        };
        let inputs = native::direct_inputs(
            &selected.request,
            &selected.profiles,
            Some(values),
            hook.as_ref(),
            selected.publish_route,
        )?;
        if inputs.review_identity() != *selected.review.compiler_identity() {
            return Err(refused());
        }
        selected.assert_fresh(candidate)?;
        Ok((selected, inputs))
    }

    pub fn resolve(
        mut self,
        candidate: &Candidate,
        image_pins: &native::ImagePins,
    ) -> Result<Selected, CandidateError> {
        // Never turn a Direct VM review into a pool image resolution.
        if self.direct || (self.inputs.host.is_some() && self.selected.hooks.is_none()) {
            return Err(refused());
        }
        if matches!(self.selected.git, GitMarker::Linked(_))
            && self.inputs.local_resolution.inherit_local
        {
            return Err(refused());
        }
        self.inputs.pin_images(image_pins)?;
        if self
            .inputs
            .workloads
            .values()
            .any(|workload| !super::image_id(&workload.image))
        {
            return Err(super::refused());
        }
        if !image_pins.is_empty() {
            self.selected.review = native_input::Review::new(
                self.selected.authored_review.scope(),
                self.inputs.review_identity(),
            )?;
            self.selected.image_pins = image_pins.clone();
        }
        self.selected.assert_fresh(candidate)?;
        Ok(self.selected)
    }
}

/// Compile without executing or contacting a registry. Only a complete
/// immutable resolution can turn the result into an executable selection.
pub fn preview(candidate: &Candidate, options: Options<'_>) -> Result<Preview, CandidateError> {
    preview_frontend(candidate, options, None, None)
}

/// Review the frontend's exact worktree selection for Direct VM only.
pub fn preview_direct(
    candidate: &Candidate,
    options: Options<'_>,
    local: &DirectLocal,
) -> Result<Preview, CandidateError> {
    preview_frontend(
        candidate,
        options,
        None,
        Some(DirectRequest { local, host: None }),
    )
}

/// Read-only review of an explicitly frontend-owned finite hook plan.
/// No pool resolution is allowed. The runtime needs its live parent lease
/// to turn this particular review into a direct launch.
pub fn preview_direct_finite(
    candidate: &Candidate,
    options: Options<'_>,
    local: &DirectLocal,
    semantic: &str,
) -> Result<Preview, CandidateError> {
    preview_frontend(
        candidate,
        options,
        None,
        Some(DirectRequest {
            local,
            host: Some(DirectHost {
                semantic,
                names: None,
            }),
        }),
    )
}

/// Preview only. The normalized host names must match exactly. A process
/// request cannot acquire a pool image selection or a guest launch here.
/// Any route must be the one selected by the publishing owner.
pub fn preview_direct_processes(
    candidate: &Candidate,
    options: Options<'_>,
    local: &DirectLocal,
    semantic: &str,
    names: &[String],
) -> Result<Preview, CandidateError> {
    if names.is_empty() {
        return Err(refused());
    }
    preview_frontend(
        candidate,
        options,
        None,
        Some(DirectRequest {
            local,
            host: Some(DirectHost {
                semantic,
                names: Some(names),
            }),
        }),
    )
}

struct DirectRequest<'a> {
    local: &'a DirectLocal,
    host: Option<DirectHost<'a>>,
}

struct DirectHost<'a> {
    semantic: &'a str,
    names: Option<&'a [String]>,
}

fn preview_frontend(
    candidate: &Candidate,
    options: Options<'_>,
    hooks: Option<hooks::Permit>,
    direct: Option<DirectRequest<'_>>,
) -> Result<Preview, CandidateError> {
    let worktree = direct
        .as_ref()
        .map_or(&DirectLocal::Unspecified, |request| request.local);
    let deadline = Deadline::from_instant(options.deadline)?;
    if !super::hex(options.run, 32)
        || options.profiles.len() > 64
        || options.profiles.iter().any(|profile| {
            profile.is_empty() || profile.len() > 256 || profile.chars().any(char::is_control)
        })
    {
        return Err(refused());
    }
    let root = options.project;
    if !root.is_absolute()
        || root
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(refused());
    }
    let project_file = family(root)?;
    let root_identity = directory(root)?;
    let hack_identity = directory(&root.join(".hack"))?;
    let workspace = candidate
        .plan_with_branch(root, options.branch)
        .map_err(|_| refused())?;
    if workspace.source != root {
        return Err(refused());
    }
    let (project, text) = document(&root.join(project_file), true)?;
    let (local, checkout_local) = document(&root.join(".hack/hack.local.json"), false)?;
    let git = git_marker(root)?;
    let project_text = text.ok_or_else(refused)?;
    let (primary, primary_local) = if let DirectLocal::Primary(primary) = worktree {
        // Validate authored opt-in before reading *any* primary files.
        if !matches!(git, GitMarker::Linked(_))
            || !matches!(
                hack_config_compiler::compile(project_text.as_bytes(), options.profiles),
                hack_config_compiler::CompileResult::Success {plan, ..} if plan.worktree.inherit_local
            )
        {
            return Err(refused());
        }
        let (pin, local) = linked::Pin::read(root, primary)?;
        (Some(pin), local)
    } else {
        (None, None)
    };
    let mut writer = Bounded(Vec::new());
    serde_json::to_writer(
        &mut writer,
        &EnvPlanRequest {
            request_version: 1,
            project: project_text,
            primary_local,
            checkout_local,
            explicit_overlay: options.explicit_overlay,
            global_domain: options.global_domain.map(str::to_owned),
            explicit_domain: None,
            branch: options.branch.map(str::to_owned),
            env_metadata: options.metadata,
        },
    )
    .map_err(|_| refused())?;
    let inputs = if let Some(request) = &direct {
        if hooks.is_some() {
            return Err(refused());
        }
        let host = if let Some(DirectHost { semantic, names }) = request.host.as_ref() {
            if !super::hex(semantic, 64) {
                return Err(refused());
            }
            Some(native::FrontendHooks::direct(
                semantic,
                names.map(<[String]>::to_vec),
            ))
        } else {
            None
        };
        native::direct_inputs(
            &writer.0,
            options.profiles,
            None,
            host.as_ref(),
            options.publish_route,
        )?
    } else if let Some(hooks) = &hooks {
        hooks.verify()?;
        if options.publish_route {
            // HACK-2947: a hook owner publishes the route like the plain graph
            // owner. The review refuses a permit that names host processes.
            native::review_frontend_routed(
                &writer.0,
                options.profiles,
                &hooks.capability(),
                &native::RoutePermit::publishing_owner(),
            )?
        } else {
            native::review_frontend(&writer.0, options.profiles, &hooks.capability())?
        }
    } else if options.publish_route {
        native::review_routed(
            &writer.0,
            options.profiles,
            &native::RoutePermit::publishing_owner(),
        )?
    } else {
        native::review_inputs(&writer.0, options.profiles)?
    };
    if matches!(git, GitMarker::Linked(_))
        && inputs.local_resolution.inherit_local
        && matches!(worktree, DirectLocal::Unspecified)
    {
        return Err(refused());
    }
    let scope = native_input::Scope {
        namespace: &workspace.namespace,
        run: options.run,
    };
    let authored_review = native_input::Review::new(scope, inputs.review_identity())?;
    let selected = Selected {
        direct_hooks: None,
        processes: None,
        project_source: super::source::Selection::new(root, &inputs)?,
        publish_route: options.publish_route,
        hooks,
        source: None,
        candidate_root: candidate.state_root.clone(),
        root: root.to_owned(),
        branch: options.branch.map(str::to_owned),
        root_identity,
        hack_identity,
        project_file,
        project: project.ok_or_else(refused)?,
        local,
        git,
        primary,
        request: writer.0,
        profiles: options.profiles.to_owned(),
        review: authored_review.clone(),
        authored_review,
        image_pins: native::ImagePins::new(),
        deadline,
    };
    selected.assert_fresh(candidate)?;
    Ok(Preview {
        direct: direct.is_some(),
        selected,
        inputs,
    })
}

#[cfg(test)]
mod tests;
