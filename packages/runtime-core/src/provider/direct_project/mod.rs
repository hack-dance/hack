//! Project-scoped Direct VMM lifecycle for the installed CLI. Selection is
//! pure. The checkout reserves its mapping, then enrolls it in the native
//! home, and confirms the mapping before any image, volume or VM operation.
//! Neither a failed launch nor a stopped VM releases that ownership.
use super::{
    direct_vmm::{
        DirectVmmRuntime, DirectVmmServiceSpec, compile_stack_manifest_with_agent,
        host::{self, Limits},
    },
    graph, hot_reload,
    image_policy::ImagePolicy,
    lifecycle, state,
};
use crate::{
    Candidate, CandidateError,
    project::{NormalizedComposeOptions, inputs},
};
use ownership::{Access, Enrollment, Phase, changed};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::Read,
    path::PathBuf,
    time::{Duration, Instant},
};

pub mod attach;
#[cfg(feature = "native-config-plan")]
pub mod authored;
mod idle;
pub use idle::inspect_idle;
pub(super) mod images;
mod ownership;
mod plan;
mod reclaim;
pub(crate) mod routes;
pub use routes::https;
mod stack;

/// A Direct VM boots the bundled agent and has no Docker provider to fetch.
/// Do not repair, adopt or upgrade a damaged or older provider installation.
pub fn prepare_home(home: &std::path::Path) -> Result<(), CandidateError> {
    use super::setup::{self, InstallationState};
    host::guest_platform()?;
    // The inspection's host answer describes the shared pool. A Direct VM has
    // its own host rule, but must not adopt a home in any other state.
    let inspection = setup::inspect_home(home)?;
    if !matches!(
        inspection.installation_state,
        InstallationState::NotSetUp
            | InstallationState::PartialResumable
            | InstallationState::Ready
    ) {
        return Err(CandidateError::new(
            "direct_home_unavailable",
            "Unable to prepare the selected native home for Direct VMM.",
        ));
    }
    let candidate = setup::create_home(home)?;
    let runtime = DirectVmmRuntime::resolve(&candidate)?;
    // Preparing a home starts no VM, and a pull may never need one.
    lifecycle::current_boot_agent(&candidate, runtime.vmm().binary())?;
    Ok(())
}

fn invalid() -> CandidateError {
    CandidateError::new(
        "direct_project_input",
        "Invalid or changed direct VM project request.",
    )
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The CLI can be killed during a request. It shares its project lock with this
/// process, so that no other command changes the project before the request ends.
pub fn keep_frontend_claim() -> Result<(), CandidateError> {
    super::claim::adopt().map_err(|_| invalid())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    run: String,
    project: PathBuf,
    branch: Option<String>,
    namespace: String,
    owner: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    scope: Scope,
    boot: Option<String>,
    input: Option<plan::Input>,
    #[cfg(feature = "native-config-plan")]
    authored: Option<authored::Input>,
    timeout_ms: u64,
    service: Option<String>,
    argv: Option<Vec<String>>,
    workdir: Option<String>,
    #[serde(default)]
    environment: std::collections::BTreeMap<String, String>,
    tail: Option<u32>,
}

impl Request {
    pub fn read(reader: impl Read, action: &str) -> Result<Self, CandidateError> {
        const LIMIT: u64 = 256 * 1024;
        let mut bytes = Vec::new();
        reader
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| invalid())?;
        if bytes.len() as u64 > LIMIT {
            return Err(invalid());
        }
        let request: Self = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        #[cfg(feature = "native-config-plan")]
        if request.authored.is_some()
            && (request.input.is_some() || !matches!(action, "check" | "enroll" | "up" | "restart"))
        {
            return Err(invalid());
        }
        let max_timeout_ms = if action == "up" { 600_000 } else { 300_000 };
        if !(1..=max_timeout_ms).contains(&request.timeout_ms) {
            return Err(invalid());
        }
        Ok(request)
    }

    pub fn normalized_file(&self) -> Option<&str> {
        self.input.as_ref().map(|i| i.normalized_file.as_str())
    }

    fn compile(
        &self,
        candidate: &Candidate,
        bytes: &[u8],
    ) -> Result<Option<plan::Prepared>, CandidateError> {
        self.compile_for(candidate, bytes, true)
    }

    fn compile_for(
        &self,
        candidate: &Candidate,
        bytes: &[u8],
        _launch: bool,
    ) -> Result<Option<plan::Prepared>, CandidateError> {
        #[cfg(feature = "native-config-plan")]
        if let Some(input) = &self.authored {
            if self.input.is_some() || !bytes.is_empty() {
                return Err(invalid());
            }
            // Only check and enrollment may run before the frontend can
            // supply host-process readiness. This choice is never on the wire.
            let launch = _launch.then_some(graph::native::selection::DirectRun {
                run: &self.scope.run,
                plan: &input.plan,
                owner: &self.scope.owner,
                namespace: &self.scope.namespace,
                boot: self.boot.as_deref(),
            });
            return authored::compile(candidate, &self.scope, input, self.timeout_ms, launch);
        }
        plan::compile(
            candidate,
            self.options(bytes)?,
            self.input.as_ref().ok_or_else(invalid)?,
        )
    }

    fn plan(&self) -> Result<(&str, bool), CandidateError> {
        #[cfg(feature = "native-config-plan")]
        if let Some(input) = &self.authored {
            return Ok((&input.plan, input.https));
        }
        let input = self.input.as_ref().ok_or_else(invalid)?;
        Ok((&input.plan, input.https))
    }

    fn options<'a>(
        &'a self,
        bytes: &'a [u8],
    ) -> Result<NormalizedComposeOptions<'a>, CandidateError> {
        let input = self.input.as_ref().ok_or_else(invalid)?;
        Ok(NormalizedComposeOptions {
            project: &self.scope.project,
            branch: self.scope.branch.as_deref(),
            expected_namespace: &self.scope.namespace,
            compose_file: &input.compose_file,
            expected_compose_sha256: &input.original,
            compose_bytes: bytes,
            profiles: &input.profiles,
        })
    }
}

fn preflight(
    candidate: &Candidate,
    req: &Request,
    bytes: &[u8],
    limits: Limits,
) -> Result<bool, CandidateError> {
    if ownership::exists(candidate, &req.scope)? {
        return Err(changed());
    }
    if graph::has_pool_history(candidate, &req.scope.namespace)? {
        return Ok(false);
    }
    let (_, https) = req.plan()?;
    Ok(req
        .compile_for(candidate, bytes, false)?
        .is_some_and(|prepared| prepared.admitted(limits, https)))
}

fn select(
    candidate: &Candidate,
    req: &Request,
    bytes: &[u8],
    limits: Limits,
) -> Result<Value, CandidateError> {
    let eligible = preflight(candidate, req, bytes, limits)?;
    if !eligible
        && limits.builds()
        && let Some(input) = &req.input
        && plan::offers_builder(candidate, req.options(bytes)?, input)?
        && !graph::has_pool_history(candidate, &req.scope.namespace)?
    {
        return Ok(json!({"eligible":false,"oci_builds":true}));
    }
    Ok(json!({"eligible": eligible}))
}

fn enroll(
    candidate: &Candidate,
    req: &Request,
    bytes: &[u8],
    limits: Limits,
) -> Result<Value, CandidateError> {
    let fresh = !ownership::exists(candidate, &req.scope)?;
    if fresh && !preflight(candidate, req, bytes, limits)? {
        return Err(changed());
    }
    let access = if fresh {
        Access::Create
    } else {
        Access::Existing
    };
    let enrollment = Enrollment::open(candidate, &req.scope, access)?;
    if enrollment.owner.phase != Phase::Idle || enrollment.owner.plan.is_some() {
        return Err(changed());
    }
    Ok(json!({"enrolled": true}))
}

fn remaining(deadline: Instant) -> Result<u64, CandidateError> {
    let ms = deadline
        .saturating_duration_since(Instant::now())
        .as_millis() as u64;
    if ms < 1 {
        return Err(CandidateError::new(
            "direct_project_timeout",
            "Direct VM startup time expired.",
        ));
    }
    Ok(ms)
}

fn launch(
    candidate: &Candidate,
    req: &Request,
    bytes: &[u8],
    policy: &ImagePolicy,
    restart: bool,
    mut project: Enrollment,
    runtime: &DirectVmmRuntime,
) -> Result<Value, CandidateError> {
    let deadline = Instant::now() + Duration::from_millis(req.timeout_ms);
    let watch = hot_reload::Setting::from_environment()? != hot_reload::Setting::Off;
    // Refuse invalid rules before any effect. stack::start passes them to the VMM.
    hot_reload::SkipSetting::from_environment()?;
    let (plan_id, https) = req.plan()?;
    let prepared = req.compile(candidate, bytes)?;
    let mut prepared = prepared.filter(|p| p.admitted(Limits::current(), https)).ok_or_else(|| {
        CandidateError::new("direct_project_unsupported", "This project owns direct VM data. Restore a compatible configuration before starting it.")
    })?;
    if graph::has_pool_history(candidate, &req.scope.namespace)? {
        return Err(changed());
    }
    let before = stack::status(candidate, runtime, &project)?;
    let live = project.owner.phase == Phase::Running;
    if live {
        if req.boot.is_none() || !before.ready() {
            return Err(changed());
        }
    } else if project.owner.phase != Phase::Idle || !before.absent() || restart {
        return Err(changed());
    }
    // An in-place restart keeps the running VM and needs no new boot.
    if !live {
        runtime.check_host()?;
    }
    let original = prepared.execution_id(https)?;
    let selection = reclaim::selecting(candidate, deadline)?;
    let built = prepared
        .builds
        .resolve(candidate, runtime, policy, live, deadline)?;
    let execution = built.execution(original)?;
    if live {
        if project.owner.execution.as_deref() != Some(&execution) {
            return Err(CandidateError::new(
                "direct_project_active",
                "Run hack down before changing a running direct VM configuration.",
            ));
        }
        if !restart {
            return stack::report(&project, before);
        }
    }
    let (agent, digest) = lifecycle::current_boot_agent(candidate, runtime.vmm().binary())?;
    let images = images::prepare(
        candidate,
        runtime,
        &mut prepared.services,
        policy,
        &built,
        live,
    )?;
    let mut manifest = compile_stack_manifest_with_agent(
        &project.id,
        2,
        2048,
        &agent,
        &images,
        Vec::new(),
        &prepared.services,
    )?;
    match &prepared.review {
        plan::Review::Compose(input) => {
            inputs::verify_normalized_inputs(candidate, req.options(bytes)?, input)?
        }
        #[cfg(feature = "native-config-plan")]
        plan::Review::Authored(selected) => selected.assert_fresh(candidate)?,
    }
    if built.execution(prepared.execution_id(https)?)? != execution {
        return Err(changed());
    }
    manifest.shares = project.shares(
        &prepared.shares,
        &manifest.services,
        !restart,
        watch.then_some(req.scope.project.as_path()),
    )?;
    if lifecycle::current_boot_agent(candidate, runtime.vmm().binary())? != (agent, digest) {
        return Err(changed());
    }
    // Opening the selected shares may create directories or block. Recheck
    // the project, selected root and source before recording launch intent.
    #[cfg(feature = "native-config-plan")]
    if let plan::Review::Authored(selected) = &prepared.review {
        selected.assert_fresh(candidate)?;
    }
    prepared.builds.verify()?;
    let timeout = remaining(deadline)?;
    project.owner.run = Some(req.scope.run.clone());
    project.owner.phase = Phase::Starting;
    if !restart {
        project.owner.plan = Some(plan_id.to_owned());
        project.owner.execution = Some(execution);
        project.owner.https = https;
    }
    project.owner.services = prepared.services.iter().map(|s| s.id.clone()).collect();
    project.owner.completed = prepared
        .services
        .iter()
        .filter(|s| s.wait_for_exit)
        .map(|s| s.id.clone())
        .collect();
    project.owner.routes = prepared.routes;
    project.owner.published = prepared.published;
    project.owner.exposed = prepared
        .services
        .iter()
        .map(|s| (s.id.clone(), s.ports.iter().map(|p| p.guest_port).collect()))
        .collect();
    project.save()?;
    // An in-place restart keeps the original attached disks.
    if !restart {
        reclaim::record(&project, &images)?;
    }
    drop(selection);
    let boot = stack::start(candidate, runtime, &project, &manifest, timeout, restart)?;
    project.owner.boot = Some(boot);
    project.save()?;
    let after = stack::status(candidate, runtime, &project)?;
    if !after.ready() {
        return Err(changed());
    }
    let claims = routes::prepare(candidate, &project, runtime, &after)?;
    let mut report = stack::report(&project, after)?;
    project.owner.phase = Phase::Running;
    project.save()?;
    routes::publish(candidate, &project, claims)?;
    report["phase"] = json!(Phase::Running);
    Ok(report)
}

pub fn dispatch(
    candidate: &Candidate,
    action: &str,
    req: &Request,
    normalized: &[u8],
    policy: &ImagePolicy,
) -> Result<Value, CandidateError> {
    match action {
        "check" => return select(candidate, req, normalized, Limits::current()),
        "enroll" => return enroll(candidate, req, normalized, Limits::current()),
        "up" | "restart" | "down" | "ps" | "exec" | "logs" => (),
        _ => return Err(invalid()),
    }
    let deadline = Instant::now() + Duration::from_millis(req.timeout_ms);
    let project = Enrollment::open(
        candidate,
        &req.scope,
        Access::for_action(action, req.timeout_ms),
    )?;
    if project.owner.phase != Phase::Idle
        && (project.owner.run.as_ref() != Some(&req.scope.run)
            || (req.boot.is_some() && req.boot != project.owner.boot))
    {
        return Err(changed());
    }
    if project.owner.phase == Phase::Idle
        && req.boot.is_some()
        && (!matches!(action, "ps" | "down") || project.owner.run.as_ref() != Some(&req.scope.run))
    {
        return Err(changed());
    }
    let runtime = DirectVmmRuntime::resolve(candidate)?;
    let result = match action {
        "up" | "restart" => launch(
            candidate,
            req,
            normalized,
            policy,
            action == "restart",
            project,
            &runtime,
        ),
        "down" => stack::stop(candidate, &runtime, project, req.timeout_ms),
        "ps" => stack::report(&project, stack::status(candidate, &runtime, &project)?),
        "exec" | "logs" => stack::query(candidate, &runtime, &project, action, req),
        _ => Err(invalid()),
    };
    reclaim::after(action, result, deadline, || {
        reclaim::collect(candidate, runtime.image_store())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_up_accepts_the_extended_start_deadline() {
        for (timeout, up, other) in [
            (0, false, false),
            (1, true, true),
            (300_000, true, true),
            (300_001, true, false),
            (600_000, true, false),
            (600_001, false, false),
        ] {
            let body = json!({
                "scope": {
                    "project": "/project", "namespace": "a".repeat(64),
                    "owner": "b".repeat(32), "run": "c".repeat(32),
                },
                "timeout_ms": timeout,
            })
            .to_string();
            for action in [
                "up", "restart", "check", "enroll", "ps", "down", "exec", "logs",
            ] {
                assert_eq!(
                    Request::read(body.as_bytes(), action).is_ok(),
                    if action == "up" { up } else { other },
                    "{action} {timeout}ms"
                );
            }
        }
    }
}

#[cfg(test)]
mod dockerfile_tests {
    use super::*;
    use crate::provider::{image_build::direct::PLACEHOLDER, setup};
    use sha2::{Digest, Sha256};
    use std::{
        fs::{self, OpenOptions},
        os::unix::fs::OpenOptionsExt,
    };

    const ORIGINAL: &str = "services:\n  api:\n    build: ../api\n";

    struct Fixture {
        root: PathBuf,
        candidate: Candidate,
        data: Value,
        normalized: Vec<u8>,
    }

    impl Fixture {
        fn new() -> Self {
            let root = crate::private_test_root(
                &std::env::temp_dir().canonicalize().unwrap(),
                "direct-build",
            );
            let project = root.join("project");
            fs::create_dir_all(project.join(".hack")).unwrap();
            fs::create_dir_all(project.join("api")).unwrap();
            fs::write(
                project.join("api/Dockerfile"),
                "FROM scratch\nCOPY file /app\nCMD [\"/app\"]\n",
            )
            .unwrap();
            fs::write(project.join("api/file"), "one").unwrap();
            fs::write(project.join(".hack/docker-compose.yml"), ORIGINAL).unwrap();
            let checkout = root.join("checkout");
            state::private_directory(&checkout).unwrap();
            let candidate = Candidate::discover(&checkout).unwrap();
            let namespace = candidate.plan(&project).unwrap().namespace;
            let original = format!("{:x}", crate::Hex(Sha256::digest(ORIGINAL)));
            let normalized = json!({"services":{"api":{"image":PLACEHOLDER}}})
                .to_string()
                .into_bytes();
            assert_eq!(
                format!("{:x}", crate::Hex(Sha256::digest(&normalized))),
                "cd7848139b6dfd61dedd36ac963875523529812289ef0874215cc799d154d5b9"
            );
            let plan = crate::project::plan_normalized(
                &candidate,
                NormalizedComposeOptions {
                    project: &project,
                    branch: None,
                    expected_namespace: &namespace,
                    expected_compose_sha256: &original,
                    compose_file: std::path::Path::new(".hack/docker-compose.yml"),
                    compose_bytes: &normalized,
                    profiles: &[],
                },
            )
            .unwrap();
            let data = json!({
                "scope":{"project":project, "run":"a".repeat(32),"owner":"b".repeat(32),"namespace":namespace},
                "input":{
                    "plan":plan.plan_id, "compose_file":".hack/docker-compose.yml",
                    "original":original,"normalized_file":"snapshot","profiles":[],
                    "shared_source":true, "environment":{},
                }, "timeout_ms":60000,
            });
            Self {
                root,
                candidate,
                data,
                normalized,
            }
        }

        fn query(&self) -> Result<Value, CandidateError> {
            let request = Request::read(self.data.to_string().as_bytes(), "check")?;
            select(&self.candidate, &request, &self.normalized, Limits::ALL)
        }

        // Check can inspect the artifact but cannot trust or execute it. A
        // synthetic file of the exact length must still fail the staging hash.
        fn stage_placeholder(&self) -> PathBuf {
            let pin = setup::oci_builder::pin().unwrap();
            let downloads = setup::download_directory(&self.candidate);
            state::private_directory(&downloads).unwrap();
            let file = downloads.join(pin.name().unwrap());
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&file)
                .unwrap()
                .set_len(pin.size_bytes)
                .unwrap();
            file
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.root).unwrap();
        }
    }

    #[test]
    fn only_direct_observers_wait_for_the_project_lease() {
        let f = Fixture::new();
        let req = Request::read(f.data.to_string().as_bytes(), "up").unwrap();
        let open = |access| Enrollment::open(&f.candidate, &req.scope, access);
        let first = open(Access::Create).unwrap();
        let refused = |action, limit| open(Access::for_action(action, limit)).err().unwrap().code;

        state::with_lease_wait_fallback(Duration::ZERO, || {
            for action in ["ps", "logs"] {
                assert_eq!(
                    refused(action, 500),
                    state::SERVICE_LEASE_WAIT_FALLBACK_CODE
                );
            }
            for action in ["up", "restart", "down", "exec"] {
                assert_eq!(refused(action, 500), "provider_busy");
            }
        });
        for action in ["ps", "logs"] {
            assert_eq!(refused(action, 5), "provider_busy");
        }
        assert!(
            matches!(Access::for_action("logs", 300_000), Access::Observe(t) if t == Duration::from_secs(1))
        );

        // Holding the observer's lease excludes a competing writer until drop.
        std::thread::scope(|s| {
            s.spawn(move || {
                std::thread::sleep(Duration::from_millis(25));
                drop(first);
            });
            let reader = open(Access::for_action("logs", 1000)).unwrap();
            assert_eq!(refused("restart", 1000), "provider_busy");
            drop(reader);
        });
        drop(open(Access::Existing).unwrap());
    }

    #[test]
    fn direct_observation_must_revalidate_the_checkout_and_owner() {
        let f = Fixture::new();
        let req = Request::read(f.data.to_string().as_bytes(), "up").unwrap();
        let open = |access| Enrollment::open(&f.candidate, &req.scope, access);
        let first = open(Access::Create).unwrap();
        let moved = f.root.join("old-project");
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|threads| {
            let path = &req.scope.project;
            let destination = &moved;
            let barrier = &start;
            threads.spawn(move || {
                barrier.wait();
                std::thread::sleep(Duration::from_millis(30));
                fs::rename(path, destination).unwrap();
                fs::create_dir(path).unwrap();
                fs::create_dir(path.join(".hack")).unwrap();
                drop(first);
            });
            start.wait();
            assert_eq!(
                open(Access::for_action("logs", 1000)).err().unwrap().code,
                "direct_project_changed"
            );
        });

        fs::rename(&req.scope.project, f.root.join("new-project")).unwrap();
        fs::rename(moved, &req.scope.project).unwrap();
        let mut writer = open(Access::Existing).unwrap();
        writer.owner.token = "c".repeat(32);
        writer.save().unwrap();
        drop(writer);
        assert_eq!(
            open(Access::for_action("ps", 1000)).err().unwrap().code,
            "direct_project_changed"
        );
    }

    #[test]
    fn skip_rules_reach_the_vmm_only_on_the_request_that_boots_it() {
        use crate::provider::{
            direct_vmm::image_ingest::ImageStoreCli, vm_backend::HackVmmBackend,
        };
        const CHILD: &str = "HACK_TEST_DIRECT_SKIP_RULES";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .env(CHILD, "1")
                .env(hot_reload::SKIP_SETTING, "dist, /src/generated")
                .args(["--nocapture", "--exact", "provider::direct_project::dockerfile_tests::skip_rules_reach_the_vmm_only_on_the_request_that_boots_it"])
                .output()
                .unwrap();
            let out = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && out.contains("1 passed"),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        let f = Fixture::new();
        let stub = f.root.join("hack-vmm");
        fs::write(
            &stub,
            "#!/bin/sh\ncat >/dev/null\nprintf '{\"skip\":\"%s\"}' \"$HACK_VMM_HOT_RELOAD_SKIP\"\n",
        )
        .unwrap();
        fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        let runtime = DirectVmmRuntime::from_parts(
            HackVmmBackend::from_paths(&stub, None).unwrap(),
            ImageStoreCli::from_binary(stub.clone()),
        );
        let req = Request::read(f.data.to_string().as_bytes(), "up").unwrap();
        let project = Enrollment::open(&f.candidate, &req.scope, Access::Create).unwrap();
        for (action, skip) in [("up", "dist,/src/generated"), ("restart", ""), ("ps", "")] {
            let sent =
                stack::invoke(&f.candidate, &runtime, &project, action, &[], &[], 1000).unwrap();
            assert_eq!(sent, json!({"skip": skip}), "{action}");
        }
    }

    #[test]
    fn hot_reload_covers_source_binds_and_never_named_volumes() {
        use crate::provider::direct_vmm::stack_plan::CompiledStackService;
        use plan::{Share, Source};
        let f = Fixture::new();
        let req = Request::read(f.data.to_string().as_bytes(), "up").unwrap();
        let project = req.scope.project.as_path();
        let mut enrollment = Enrollment::open(&f.candidate, &req.scope, Access::Create).unwrap();
        let shares = [
            (Source::Bind(project.into()), false),
            (Source::Bind(project.join("api")), true),
            (Source::Volume("data".into()), false),
        ]
        .map(|(source, readonly)| Share { source, readonly });
        let services: Vec<CompiledStackService> = serde_json::from_value(json!([{
            "id":"api", "erofs_devices":[], "argv":[], "env":[], "workdir":"/",
            "memory_max_mib":64, "depends_on":[], "ports":[],
            "mounts":[{"source":"/mnt/shares/h2","target":"/data"}],
        }]))
        .unwrap();
        let root = project.to_str();
        for (create, watched, binds) in [(true, Some(project), root), (false, None, None)] {
            let mounted = enrollment
                .shares(&shares, &services, create, watched)
                .unwrap();
            assert_eq!(
                mounted
                    .iter()
                    .map(|s| (s.read_only, s.hot_reload_root.as_deref()))
                    .collect::<Vec<_>>(),
                [(false, binds), (true, binds), (false, None)]
            );
        }
    }

    #[test]
    fn check_negotiates_without_side_effects_and_never_enrolls_a_bare_placeholder() {
        let mut f = Fixture::new();
        assert_eq!(f.query().unwrap(), json!({"eligible":false}));
        assert!(!f.candidate.state_root.exists());
        let file = f.stage_placeholder();
        assert_eq!(
            f.query().unwrap(),
            json!({"eligible":false,"oci_builds":true})
        );
        let req = Request::read(f.data.to_string().as_bytes(), "enroll").unwrap();
        assert!(enroll(&f.candidate, &req, &f.normalized, Limits::ALL).is_err());
        f.data["input"]["builds"] = json!({"api":{"context":"api","dockerfile":"Dockerfile","args":{},"target":null,"policy":"missing"}});
        assert_eq!(f.query().unwrap(), json!({"eligible":true}));
        let req = Request::read(f.data.to_string().as_bytes(), "up").unwrap();
        let prepared = req.compile(&f.candidate, &f.normalized).unwrap().unwrap();
        prepared.builds.verify().unwrap();
        fs::write(f.root.join("project/api/file"), "two").unwrap();
        assert!(prepared.builds.verify().is_err());
        for dir in ["run", "direct", "artifacts"] {
            assert!(!f.candidate.state_root.join(dir).exists());
        }
        assert!(setup::oci_builder::stage(&f.candidate, &f.root).is_err());
        fs::remove_file(file).unwrap();
        assert!(f.query().is_err());
    }

    #[test]
    fn only_fresh_builds_may_select_the_pool_for_the_direct_context_limit() {
        let mut f = Fixture::new();
        f.stage_placeholder();
        f.data["input"]["builds"] = json!({"api":{"context":"api","dockerfile":"Dockerfile","args":{},"target":null,"policy":"missing"}});
        assert_eq!(f.query().unwrap(), json!({"eligible":true}));
        let req = Request::read(f.data.to_string().as_bytes(), "up").unwrap();
        let admitted = req.compile(&f.candidate, &f.normalized).unwrap().unwrap();
        fs::File::create(f.root.join("project/api/large"))
            .unwrap()
            .set_len(512 * 1024 * 1024 + 1)
            .unwrap();
        // Adding a file changed the source inventory. A stale plan must
        // still refuse before considering a fresh engine selection.
        assert_eq!(f.query().unwrap_err().code, "direct_project_input");
        assert_eq!(
            admitted.builds.verify().unwrap_err().code,
            "direct_build_context_limit"
        );
        let refreshed =
            crate::project::plan_normalized(&f.candidate, req.options(&f.normalized).unwrap())
                .unwrap();
        f.data["input"]["plan"] = json!(refreshed.plan_id);
        assert_eq!(f.query().unwrap(), json!({"eligible":false}));
        let enrollment = Request::read(f.data.to_string().as_bytes(), "enroll").unwrap();
        assert!(
            enrollment
                .compile(&f.candidate, &f.normalized)
                .unwrap()
                .is_none()
        );
        assert!(enroll(&f.candidate, &enrollment, &f.normalized, Limits::ALL).is_err());
        assert!(!f.candidate.state_root.join("direct").exists());
    }

    #[test]
    fn builds_must_cover_exactly_the_active_placeholders_and_obey_admission() {
        let mut f = Fixture::new();
        f.stage_placeholder();
        let spec = json!({"context":"api","dockerfile":"Dockerfile","args":{},"target":null,"policy":"missing"});
        for map in [
            json!({}),
            json!({"other":spec}),
            json!({"api":spec,"other":spec}),
        ] {
            f.data["input"]["builds"] = map;
            assert!(f.query().is_err());
        }
        for (field, value) in [
            ("target", json!("--frontend=other")),
            ("dockerfile", json!("/file")),
            ("context", json!("../outside")),
            ("policy", json!("never")),
            ("unknown", json!("not understood")),
        ] {
            let mut edited = spec.clone();
            edited[field] = value;
            f.data["input"]["builds"] = json!({"api":edited});
            assert!(f.query().is_err(), "{field}");
        }
        let mut args = spec;
        args["args"] = json!({"VALUE":"fixture"});
        f.data["input"]["builds"] = json!({"api":args});
        assert_eq!(f.query().unwrap(), json!({"eligible":false}));
        assert!(!f.candidate.state_root.join("direct").exists());
    }

    /// A stub `hack-vmm` reports the setting that each Direct launch path sends. An unset
    /// value must stay unset: `hack-vmm` owns the default (on).
    #[test]
    fn both_launch_paths_send_the_callers_memory_setting_to_the_vmm() {
        use crate::provider::{
            direct_vmm::{BALLOON_RECLAIM_ENV, image_ingest::ImageStoreCli},
            vm_backend::HackVmmBackend,
        };
        const CHILD: &str = "HACK_TEST_DIRECT_BALLOON";
        let Some(expected) = std::env::var_os(CHILD) else {
            for value in [None, Some("0"), Some("off"), Some("1")] {
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                child
                    .env_remove(BALLOON_RECLAIM_ENV)
                    .env(CHILD, value.unwrap_or("unset"))
                    .args(["--nocapture", "--exact", "provider::direct_project::dockerfile_tests::both_launch_paths_send_the_callers_memory_setting_to_the_vmm"]);
                if let Some(value) = value {
                    child.env(BALLOON_RECLAIM_ENV, value);
                }
                let result = child.output().unwrap();
                assert!(
                    result.status.success()
                        && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
                    "{value:?}: {}",
                    String::from_utf8_lossy(&result.stderr)
                );
            }
            return;
        };
        let f = Fixture::new();
        let stub = f.root.join("hack-vmm");
        fs::write(
            &stub,
            "#!/bin/sh\ncat >/dev/null\nprintf '{\"action\":\"%s\",\"balloon\":\"%s\"}' \"$2\" \"${SMOLVM_BALLOON_RECLAIM-unset}\"\n",
        )
        .unwrap();
        fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        let runtime = DirectVmmRuntime::from_parts(
            HackVmmBackend::from_paths(&stub, None).unwrap(),
            ImageStoreCli::from_binary(stub.clone()),
        );
        let sent = json!({"action":"up", "balloon":expected.to_str().unwrap()});

        let req = Request::read(f.data.to_string().as_bytes(), "up").unwrap();
        let project = Enrollment::open(&f.candidate, &req.scope, Access::Create).unwrap();
        assert_eq!(
            stack::invoke(&f.candidate, &runtime, &project, "up", &[], &[], 1000).unwrap(),
            sent
        );

        let manifest = serde_json::from_value(json!({
            "name":"api", "cpus":1, "memory_mib":512, "disks":[], "shares":[], "services":[],
        }))
        .unwrap();
        assert_eq!(
            runtime.up(&f.candidate, "api", &manifest, 1000).unwrap(),
            sent
        );
    }
}
