use super::*;
use serde_json::{Value, json};
use std::{
    os::unix::fs::{DirBuilderExt, FileTypeExt, symlink},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

struct Fixture {
    root: PathBuf,
    project: PathBuf,
    candidate: Candidate,
}
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "hack-native-selection-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let home = root.join("home");
        let project = root.join("project");
        for path in [&home, &project, &project.join(".hack")] {
            fs::DirBuilder::new().mode(0o700).create(path).unwrap();
        }
        let candidate = Candidate::discover(&home).unwrap();
        let fixture = Self {
            root,
            project,
            candidate,
        };
        fixture.write_project(basic());
        fixture
    }
    fn marker(&self) -> PathBuf {
        self.project.join(".hack/hack.project.json")
    }
    fn write_project(&self, value: Value) {
        fs::write(self.marker(), value.to_string()).unwrap();
    }
    fn options(&self) -> Options<'_> {
        Options {
            project: &self.project,
            branch: Some("feature-one"),
            run: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            profiles: &[],
            explicit_overlay: None,
            metadata: metadata(json!({"web":{}})),
            deadline: Instant::now() + Duration::from_secs(60),
            publish_route: false,
            global_domain: None,
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}
fn basic() -> Value {
    json!({"schema_version":1,"name":"fixture","services":{"web":{"image":format!("sha256:{}","a".repeat(64)),"command":{"exec":["/bin/echo","authored-canary","$RAW"]}}}})
}

#[test]
fn tagged_source_wire_is_disjoint_and_its_snapshot_remains_bound_before_preparation() {
    let fixture = Fixture::new();
    let path = fixture.root.join("source.json");
    let valid = json!({"version":2,"kind":"native-graph-source","project":fixture.project,"branch":"feature-one","run":"b".repeat(32),"profiles":[],"overlay":"inherit","env_metadata":{"metadata_version":1,"overlay":null,"overlay_exists":false,"workloads":{"web":{}},"inactive_scopes":[]}});
    fs::write(&path, valid.to_string()).unwrap();
    let selected = Source::read(&path)
        .unwrap()
        .select(&fixture.candidate, fixture.options().deadline)
        .unwrap();
    let direct = select(&fixture.candidate, fixture.options()).unwrap();
    assert_eq!(selected.review().review_id(), direct.review().review_id());
    fs::write(&path, format!("{valid}\n")).unwrap();
    selection_refused(selected.prepare(&fixture.candidate, &native::ManagedValues::new()));
    for (key, value) in [
        ("version", json!(1)),
        ("kind", json!("normalized-compose")),
        ("normalized_compose_sha256", json!("c".repeat(64))),
        ("values", json!("synthetic-private")),
        ("overlay", Value::Null),
    ] {
        let mut bad = valid.clone();
        bad[key] = value;
        fs::write(&path, bad.to_string()).unwrap();
        selection_refused(Source::read(&path));
    }
}
fn metadata(workloads: Value) -> EnvMetadata {
    serde_json::from_value(json!({"metadata_version":1,"overlay":null,"overlay_exists":false,"workloads":workloads,"inactive_scopes":[]})).unwrap()
}
fn selection_refused<T>(result: Result<T, CandidateError>) {
    let error = result.err().expect("expected selection refusal");
    assert_eq!(error.code, "native_graph_selection");
    let output = serde_json::to_string(&error).unwrap();
    assert!(!output.contains("authored-canary"));
    assert!(!output.contains("synthetic-private"));
}

#[test]
fn exact_native_files_bind_candidate_namespace_and_delivered_process_without_state() {
    let fixture = Fixture::new();
    let options = fixture.options();
    let deadline = options.deadline;
    let selected = select(&fixture.candidate, options).unwrap();
    assert_eq!(
        selected.review().scope().namespace,
        fixture
            .candidate
            .plan_with_branch(&fixture.project, Some("feature-one"))
            .unwrap()
            .namespace
    );
    assert_eq!(selected.project_root(), fixture.project);
    assert!(selected.remaining().unwrap() <= deadline);
    let prepared = selected
        .prepare(&fixture.candidate, &native::ManagedValues::new())
        .unwrap();
    prepared.assert_fresh(&fixture.candidate).unwrap();
    let configured =
        super::super::configuration(prepared.input(), "cccccccccccccccccccccccccccccccc").unwrap();
    assert_eq!(
        configured.containers()["web"]["Cmd"],
        json!(["/bin/echo", "authored-canary", "$RAW"])
    );
    assert!(prepared.remaining().unwrap() <= deadline);
    assert!(!fixture.candidate.state_root.exists());
}

#[test]
fn changed_authored_document_new_local_or_legacy_family_refuse_before_private_preparation() {
    for case in 0..3 {
        let fixture = Fixture::new();
        let mut options = fixture.options();
        options.metadata = metadata(json!({"web":{"TOKEN":{"scope":"web","secret":true}}}));
        let selected = select(&fixture.candidate, options).unwrap();
        match case {
            0 => {
                let mut value = basic();
                value["services"]["web"]["command"] = json!({"exec":["/bin/false"]});
                fixture.write_project(value);
            }
            1 => fs::write(
                fixture.project.join(".hack/hack.local.json"),
                "{\"schema_version\":1,\"environment\":{\"default_overlay\":null}}",
            )
            .unwrap(),
            _ => fs::write(
                fixture.project.join(".hack/docker-compose.yml"),
                "services: {}",
            )
            .unwrap(),
        }
        // Missing caller-private values would fail compilation if acquisition
        // freshness did not refuse first. No copied values or pending handle exists.
        selection_refused(selected.prepare(&fixture.candidate, &native::ManagedValues::new()));
        assert!(!fixture.candidate.state_root.exists());
    }
}

#[test]
fn branch_profile_and_checkout_local_selection_are_compiler_owned() {
    let fixture = Fixture::new();
    let mut value = basic();
    value["profiles"] = json!(["debug"]);
    value["jobs"] = json!({"debug":{"image":format!("sha256:{}","a".repeat(64)),"profiles":["debug"],"command":{"exec":["/bin/true"]}}});
    fixture.write_project(value);
    let mut plain = fixture.options();
    plain.metadata = metadata(json!({"web":{},"debug":{}}));
    let plain = select(&fixture.candidate, plain).unwrap();
    let profiles = ["debug".into()];
    let mut active = fixture.options();
    active.profiles = &profiles;
    active.metadata = metadata(json!({"web":{},"debug":{}}));
    let active = select(&fixture.candidate, active).unwrap();
    assert_eq!(
        active.review().compiler_identity().selected_profiles,
        ["debug"]
    );
    assert_ne!(plain.review().review_id(), active.review().review_id());
    let mut branch = fixture.options();
    branch.branch = Some("feature-two");
    branch.metadata = metadata(json!({"web":{},"debug":{}}));
    assert_ne!(
        plain.review().review_id(),
        select(&fixture.candidate, branch)
            .unwrap()
            .review()
            .review_id()
    );
    fs::write(
        fixture.project.join(".hack/hack.local.json"),
        "{\"schema_version\":1,\"environment\":{\"default_overlay\":null}}",
    )
    .unwrap();
    let mut local = fixture.options();
    local.metadata = metadata(json!({"web":{},"debug":{}}));
    let local = select(&fixture.candidate, local).unwrap();
    assert_ne!(
        plain.review().compiler_identity().local_resolution_hash,
        local.review().compiler_identity().local_resolution_hash
    );
}

/// HACK-1300: plan/frontend-plan refuse what serve's lowering refuses, with its
/// closed `native_graph_admission` code, before startup can reserve anything.
#[test]
fn repository_digest_and_tag_images_refuse_plan_with_the_lowering_code_and_no_state() {
    let digest = format!("docker.io/library/busybox@sha256:{}", "e".repeat(64));
    for (field, image) in [
        ("services", digest.as_str()),
        ("services", "busybox@sha256:not-a-content-id"),
        ("services", "busybox:1.37"),
        ("jobs", digest.as_str()),
    ] {
        let fixture = Fixture::new();
        let mut value = basic();
        if field == "jobs" {
            value["jobs"] = json!({"seed":{"image":image,"command":{"exec":["/bin/true"]}}});
        } else {
            value["services"]["web"]["image"] = json!(image);
        }
        fixture.write_project(value);
        let mut options = fixture.options();
        options.metadata = metadata(if field == "jobs" {
            json!({"web":{},"seed":{}})
        } else {
            json!({"web":{}})
        });
        let error = select(&fixture.candidate, options).err().unwrap();
        assert_eq!(error.code, "native_graph_admission");
        // Byte-identical to the serve-time lowering refusal; never the authored value.
        assert_eq!(
            serde_json::to_string(&error).unwrap(),
            serde_json::to_string(&super::super::refused()).unwrap()
        );
        assert!(!serde_json::to_string(&error).unwrap().contains("busybox"));
        assert!(!fixture.candidate.state_root.exists());
    }
    // Control: the same digest on a workload outside the selected profiles is not
    // lowered by serve, so plan admits it; selecting the profile refuses.
    let fixture = Fixture::new();
    let mut value = basic();
    value["profiles"] = json!(["debug"]);
    value["jobs"] =
        json!({"debug":{"image":digest,"profiles":["debug"],"command":{"exec":["/bin/true"]}}});
    fixture.write_project(value);
    let mut plain = fixture.options();
    plain.metadata = metadata(json!({"web":{},"debug":{}}));
    select(&fixture.candidate, plain).unwrap();
    let profiles = ["debug".into()];
    let mut active = fixture.options();
    active.profiles = &profiles;
    active.metadata = metadata(json!({"web":{},"debug":{}}));
    assert_eq!(
        select(&fixture.candidate, active).err().unwrap().code,
        "native_graph_admission"
    );
    assert!(!fixture.candidate.state_root.exists());
}

#[test]
fn inherited_linked_worktree_inputs_refuse_without_interpreting_git_or_primary_paths() {
    let fixture = Fixture::new();
    fs::write(
        fixture.project.join(".git"),
        "gitdir: /synthetic-private-unused",
    )
    .unwrap();
    selection_refused(select(&fixture.candidate, fixture.options()));
    let mut value = basic();
    value["worktree"] = json!({"inherit_local":false});
    fixture.write_project(value);
    let selected = select(&fixture.candidate, fixture.options()).unwrap();
    selected.assert_fresh(&fixture.candidate).unwrap();
    fs::write(fixture.project.join(".git"), "gitdir: /changed-unused").unwrap();
    selection_refused(selected.assert_fresh(&fixture.candidate));
    assert!(!fixture.candidate.state_root.exists());
}

#[test]
fn marker_aliases_unsafe_types_oversize_and_directories_refuse_without_repair() {
    for case in 0..6 {
        let fixture = Fixture::new();
        let marker = fixture.marker();
        let original = fixture.root.join("original.json");
        fs::rename(&marker, &original).unwrap();
        match case {
            0 => symlink(&original, &marker).unwrap(),
            1 => fs::hard_link(&original, &marker).unwrap(),
            2 => {
                fs::DirBuilder::new().mode(0o700).create(&marker).unwrap();
            }
            3 => {
                fs::write(&marker, vec![b' '; LIMIT + 1]).unwrap();
            }
            4 => {
                let hacked = fixture.root.join("hacked");
                fs::rename(fixture.project.join(".hack"), &hacked).unwrap();
                symlink(&hacked, fixture.project.join(".hack")).unwrap();
            }
            _ => {}
        }
        selection_refused(select(&fixture.candidate, fixture.options()));
        assert!(original.exists());
        assert!(!fixture.candidate.state_root.exists());
    }
}

#[test]
fn selection_cannot_transfer_candidate_or_extend_ingress_deadline() {
    let fixture = Fixture::new();
    for delta in [Duration::ZERO, Duration::from_secs(301)] {
        let mut options = fixture.options();
        options.deadline = Instant::now() + delta;
        assert_eq!(
            select(&fixture.candidate, options).err().unwrap().code,
            "private_deadline_refused"
        );
    }
    let selected = select(&fixture.candidate, fixture.options()).unwrap();
    let other = Fixture::new();
    selection_refused(selected.assert_fresh(&other.candidate));
    let mut selected = select(&fixture.candidate, fixture.options()).unwrap();
    // Compare the stored same-clock deadline. Separate conservative conversions
    // to Instant deduct different sampling intervals and need not be equal.
    let original = selected.deadline.nanos();
    selected
        .restrict_deadline(Instant::now() + Duration::from_secs(120))
        .unwrap();
    assert!(selected.deadline.nanos() <= original);
    let shorter = Instant::now() + Duration::from_millis(100);
    selected.restrict_deadline(shorter).unwrap();
    assert!(selected.remaining().unwrap() <= shorter);
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(
        selected
            .prepare(&fixture.candidate, &native::ManagedValues::new())
            .err()
            .unwrap()
            .code,
        "private_deadline_refused"
    );
    assert!(!fixture.candidate.state_root.exists());
}

#[test]
fn run_profile_bounds_and_nonblocking_fifo_controls_refuse() {
    let fixture = Fixture::new();
    let mut options = fixture.options();
    options.run = "../../escape";
    selection_refused(select(&fixture.candidate, options));
    let profiles = vec!["debug".into(); 65];
    let mut options = fixture.options();
    options.profiles = &profiles;
    selection_refused(select(&fixture.candidate, options));
    let marker = fixture.marker();
    fs::remove_file(&marker).unwrap();
    let path = std::ffi::CString::new(marker.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: path is a live NUL-terminated CString and mode has no pointer requirements.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    selection_refused(select(&fixture.candidate, fixture.options()));
    assert!(fs::symlink_metadata(&marker).unwrap().file_type().is_fifo());
    assert!(!fixture.candidate.state_root.exists());
}

#[test]
fn frontend_hook_permit_is_versioned_scoped_and_rechecked_without_normal_graph_bypass() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let mut project = basic();
    project["host"] = json!({"up":{"before":[{"name":"prepare","command":{"exec":["true"]}}]}});
    fixture.write_project(project);
    let root = fixture.project.join(".hack/.internal/native-authored-runs");
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let run = "b".repeat(32);
    let branch = Some("feature-one");
    let key = format!(
        "{:x}",
        crate::Hex(Sha256::digest(serde_json::to_vec(&branch).unwrap()))
    );
    let private = |path: &Path, value: Value| {
        fs::write(path, value.to_string()).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        let meta = fs::symlink_metadata(path).unwrap();
        json!({"path":path,"dev":meta.dev(),"ino":meta.ino(),"sha256":format!("{:x}",crate::Hex(Sha256::digest(value.to_string().as_bytes())))})
    };
    let owner = private(
        &root.join(format!("{key}.hooks.json")),
        json!({"version":1,"kind":"native-authored-hook-owner","run":run,"project":fixture.project,"branch":branch,"selection":"a".repeat(64),"pid":unsafe{libc::getppid()},"uid":unsafe{libc::getuid()}}),
    );
    let path = root.join(format!("{run}.source.json"));
    let mut wire = json!({"version":3,"kind":"native-graph-source","project":fixture.project,"branch":branch,"run":run,"profiles":[],"overlay":"inherit","env_metadata":{"metadata_version":1,"overlay":null,"overlay_exists":false,"workloads":{"web":{}},"inactive_scopes":[],"host":{"default":{},"workloads":{}}}});
    let request = json!({"request_version":1,"project":fs::read_to_string(fixture.marker()).unwrap(),"env_metadata":wire["env_metadata"]});
    let hack_config_compiler::environment::PlanResult::Success { semantic_hash, .. } =
        hack_config_compiler::environment::plan(&serde_json::to_vec(&request).unwrap(), &[])
    else {
        panic!("real host fixture must compile")
    };
    wire["hook_permit"] = private(
        &root.join(format!("{run}.hook-preflight-permit.json")),
        json!({"version":1,"kind":"native-authored-finite-hook-permit","role":"preflight","run":run,"project":fixture.project,"branch":branch,"semantic_hash":semantic_hash,"owner":owner,"pid":unsafe{libc::getppid()},"uid":unsafe{libc::getuid()}}),
    );
    fs::write(&path, wire.to_string()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    selection_refused(Source::read(&path));
    selection_refused(Source::read_frontend(&path, true));
    let selected = Source::read_frontend(&path, false)
        .unwrap()
        .select(&fixture.candidate, fixture.options().deadline)
        .unwrap();
    assert_eq!(
        serde_json::to_value(selected.review()).unwrap()["provenance"]["input"]["semantic_hash"],
        semantic_hash
    );
    let read_pin = selected.read_pin();
    read_pin.verify(&fixture.candidate).unwrap();
    let permit = root.join(format!("{run}.hook-preflight-permit.json"));
    let original = fs::read(&permit).unwrap();
    fs::remove_file(&permit).unwrap();
    fs::write(&permit, original).unwrap();
    fs::set_permissions(&permit, fs::Permissions::from_mode(0o600)).unwrap();
    selection_refused(read_pin.verify(&fixture.candidate));
    selection_refused(selected.prepare(&fixture.candidate, &native::ManagedValues::new()));
    wire["hook_permit"] = private(
        &root.join(format!("{run}.hook-execution-permit.json")),
        json!({"version":1,"kind":"native-authored-finite-hook-permit","role":"execution","run":run,"project":fixture.project,"branch":branch,"semantic_hash":semantic_hash,"owner":owner,"pid":unsafe{libc::getppid()},"uid":unsafe{libc::getuid()}}),
    );
    fs::write(&path, wire.to_string()).unwrap();
    let execution = Source::read_frontend(&path, true)
        .unwrap()
        .select(&fixture.candidate, fixture.options().deadline)
        .unwrap();
    assert_eq!(
        serde_json::to_value(execution.review()).unwrap()["provenance"]["input"]["semantic_hash"],
        semantic_hash
    );
    let execution_read_pin = execution.read_pin();
    execution_read_pin.verify(&fixture.candidate).unwrap();
    let owner_path = root.join(format!("{key}.hooks.json"));
    let original_owner = fs::read(&owner_path).unwrap();
    fs::rename(&owner_path, root.join("preserved-owner.json")).unwrap();
    fs::write(&owner_path, original_owner).unwrap();
    fs::set_permissions(&owner_path, fs::Permissions::from_mode(0o600)).unwrap();
    selection_refused(execution_read_pin.verify(&fixture.candidate));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    selection_refused(Source::read_frontend(&path, true));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    wire["version"] = json!(2);
    wire["hook_permit"] = Value::Null;
    fs::write(&path, wire.to_string()).unwrap();
    selection_refused(Source::read(&path));
}

#[test]
fn frontend_process_source5_binds_owner_ready_and_rechecks_replacement_without_source3_bypass() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let mut project = basic();
    project["host"] = json!({"processes":{"tunnel":{"command":{"exec":["sleep","60"]}}}});
    fixture.write_project(project);
    let root = fixture.project.join(".hack/.internal/native-authored-runs");
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let run = "b".repeat(32);
    let branch = Some("feature-one");
    let key = format!(
        "{:x}",
        crate::Hex(Sha256::digest(serde_json::to_vec(&branch).unwrap()))
    );
    let private = |path: &Path, value: Value| {
        fs::write(path, value.to_string()).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        let meta = fs::symlink_metadata(path).unwrap();
        json!({"path":path,"dev":meta.dev(),"ino":meta.ino(),"sha256":format!("{:x}",crate::Hex(Sha256::digest(value.to_string().as_bytes())))})
    };
    // SAFETY: these pointer-free kernel identity queries do not mutate process state.
    let (pid, uid) = unsafe { (libc::getppid(), libc::getuid()) };
    let owner = private(
        &root.join(format!("{key}.hooks.json")),
        json!({"version":1,"kind":"native-authored-hook-owner","run":run,"project":fixture.project,"branch":branch,"selection":"a".repeat(64),"pid":pid,"uid":uid}),
    );
    let path = root.join(format!("{run}.source.json"));
    let mut wire = json!({"version":5,"kind":"native-graph-source","project":fixture.project,"branch":branch,"run":run,"profiles":[],"overlay":"inherit","env_metadata":{"metadata_version":1,"overlay":null,"overlay_exists":false,"workloads":{"web":{}},"inactive_scopes":[],"host":{"default":{},"workloads":{}}}});
    let request = json!({"request_version":1,"project":fs::read_to_string(fixture.marker()).unwrap(),"env_metadata":wire["env_metadata"]});
    let hack_config_compiler::environment::PlanResult::Success { semantic_hash, .. } =
        hack_config_compiler::environment::plan(&serde_json::to_vec(&request).unwrap(), &[])
    else {
        panic!("real process fixture must compile")
    };
    let process_owner = private(
        &root.join(format!("{run}.host-process-owner.json")),
        json!({"version":1,"kind":"native-authored-host-process-owner","run":run,"project":fixture.project,"branch":branch,"semantic_hash":semantic_hash,"pid":pid,"uid":uid,"names":["tunnel"],"compose_project":"native-authored-fixture","project_name":"fixture"}),
    );
    wire["hook_permit"] = private(
        &root.join(format!("{run}.hook-preflight-permit.json")),
        json!({"version":1,"kind":"native-authored-host-lifecycle-permit","role":"preflight","run":run,"project":fixture.project,"branch":branch,"semantic_hash":semantic_hash,"owner":owner,"pid":pid,"uid":uid,"processes":process_owner}),
    );
    fs::write(&path, wire.to_string()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    selection_refused(Source::read(&path));
    selection_refused(Source::read_frontend(&path, true));
    Source::read_frontend(&path, false)
        .unwrap()
        .select(&fixture.candidate, fixture.options().deadline)
        .unwrap();
    let mut wrong = wire.clone();
    wrong["version"] = json!(3);
    fs::write(&path, wrong.to_string()).unwrap();
    selection_refused(Source::read_frontend(&path, false));
    let ready_path = root.join(format!("{run}.host-process-ready.json"));
    let ready = private(
        &ready_path,
        json!({"version":1,"kind":"native-authored-host-process-ready","run":run,"project":fixture.project,"branch":branch,"semantic_hash":semantic_hash,"owner":process_owner,"pid":pid,"uid":uid}),
    );
    wire["hook_permit"] = private(
        &root.join(format!("{run}.hook-execution-permit.json")),
        json!({"version":1,"kind":"native-authored-host-lifecycle-permit","role":"execution","run":run,"project":fixture.project,"branch":branch,"semantic_hash":semantic_hash,"owner":owner,"pid":pid,"uid":uid,"processes":ready}),
    );
    fs::write(&path, wire.to_string()).unwrap();
    let selected = Source::read_frontend(&path, true)
        .unwrap()
        .select(&fixture.candidate, fixture.options().deadline)
        .unwrap();
    let original = fs::read(&ready_path).unwrap();
    fs::rename(&ready_path, root.join("preserved-ready")).unwrap();
    fs::write(&ready_path, original).unwrap();
    fs::set_permissions(&ready_path, fs::Permissions::from_mode(0o600)).unwrap();
    selection_refused(selected.prepare(&fixture.candidate, &native::ManagedValues::new()));
    assert!(!fixture.candidate.state_root.exists());
}

impl Fixture {
    /// Move the native document from hack.project.json to hack.config.json.
    fn use_config_file(&self) -> PathBuf {
        let config = self.project.join(".hack/hack.config.json");
        fs::rename(self.marker(), &config).unwrap();
        config
    }
}

#[test]
fn native_hack_config_json_selects_by_schema_version_and_binds_the_same_review() {
    let fixture = Fixture::new();
    let from_project = select(&fixture.candidate, fixture.options())
        .unwrap()
        .review()
        .review_id()
        .to_owned();
    fixture.use_config_file();
    let selected = select(&fixture.candidate, fixture.options()).unwrap();
    assert_eq!(selected.review().review_id(), from_project);
    let prepared = selected
        .prepare(&fixture.candidate, &native::ManagedValues::new())
        .unwrap();
    prepared.assert_fresh(&fixture.candidate).unwrap();
    let configured =
        super::super::configuration(prepared.input(), "cccccccccccccccccccccccccccccccc").unwrap();
    assert_eq!(
        configured.containers()["web"]["Cmd"],
        json!(["/bin/echo", "authored-canary", "$RAW"])
    );
}

#[test]
fn legacy_or_conflicting_hack_config_json_refuses_native_selection() {
    for text in [
        json!({"name":"acme-web"}).to_string(),
        json!([{"schema_version":1}]).to_string(),
        json!({"meta":{"schema_version":1}}).to_string(),
        "{ invalid json".to_owned(),
    ] {
        let fixture = Fixture::new();
        fs::remove_file(fixture.marker()).unwrap();
        fs::write(fixture.project.join(".hack/hack.config.json"), &text).unwrap();
        selection_refused(select(&fixture.candidate, fixture.options()));
    }
    // A native hack.config.json beside hack.project.json, or a legacy one.
    for text in [basic().to_string(), json!({"name":"acme-web"}).to_string()] {
        let fixture = Fixture::new();
        fs::write(fixture.project.join(".hack/hack.config.json"), &text).unwrap();
        selection_refused(select(&fixture.candidate, fixture.options()));
    }
    // A native hack.config.json beside authored Compose, or in .dev only.
    let fixture = Fixture::new();
    fixture.use_config_file();
    fs::write(
        fixture.project.join(".hack/docker-compose.yml"),
        "services: {}\n",
    )
    .unwrap();
    selection_refused(select(&fixture.candidate, fixture.options()));
    let fixture = Fixture::new();
    let config = fixture.use_config_file();
    fs::create_dir(fixture.project.join(".dev")).unwrap();
    fs::rename(&config, fixture.project.join(".dev/hack.config.json")).unwrap();
    selection_refused(select(&fixture.candidate, fixture.options()));
}

#[test]
fn symlinked_native_hack_config_json_refuses_without_following() {
    let fixture = Fixture::new();
    let target = fixture.root.join("elsewhere.json");
    fs::write(&target, basic().to_string()).unwrap();
    fs::remove_file(fixture.marker()).unwrap();
    symlink(&target, fixture.project.join(".hack/hack.config.json")).unwrap();
    selection_refused(select(&fixture.candidate, fixture.options()));
}

#[test]
fn switching_native_file_after_selection_refuses_before_private_preparation() {
    let fixture = Fixture::new();
    let selected = select(&fixture.candidate, fixture.options()).unwrap();
    fixture.use_config_file();
    selection_refused(selected.prepare(&fixture.candidate, &native::ManagedValues::new()));

    let fixture = Fixture::new();
    let config = fixture.use_config_file();
    let selected = select(&fixture.candidate, fixture.options()).unwrap();
    fs::rename(&config, fixture.marker()).unwrap();
    selection_refused(selected.prepare(&fixture.candidate, &native::ManagedValues::new()));
}

#[test]
fn a_publishing_source_selects_the_route_under_the_frontends_global_domain() {
    // HACK-2908: the frontend passes the machine's routing domain, so the
    // runtime's review resolves the same hostname the frontend opens.
    let fixture = Fixture::new();
    let mut project = basic();
    project["routes"] = json!({"http":{"web":{"service":"web","port":80,"hostname":"project"}}});
    fixture.write_project(project);
    let options = |publish_route: bool, global_domain: Option<&'static str>| Options {
        branch: None,
        publish_route,
        global_domain,
        ..fixture.options()
    };
    // Without the flag a routed project still refuses selection.
    assert!(select(&fixture.candidate, options(false, None)).is_err());
    let hostname = |global_domain| {
        let selected = select(&fixture.candidate, options(true, global_domain)).unwrap();
        let review = selected.review().review_id().to_owned();
        let prepared = selected
            .prepare(&fixture.candidate, &native::ManagedValues::new())
            .unwrap();
        let route = prepared.input().inputs().route.clone().unwrap();
        (review, route.routing.hostnames)
    };
    let (default_review, default_hosts) = hostname(None);
    let (global_review, global_hosts) = hostname(Some("dev.test"));
    assert_eq!(
        default_hosts,
        vec![
            "fixture.hack.local".to_owned(),
            "web.fixture.localhost".to_owned()
        ]
    );
    assert_eq!(global_hosts, vec!["fixture.dev.test".to_owned()]);
    // The domain is part of the reviewed resolution, so the two reviews differ.
    assert_ne!(default_review, global_review);

    // The source envelope carries both fields for ordinary sources only.
    let path = fixture.root.join("source.json");
    let source = |extra: Value| {
        let mut value = json!({"version":2,"kind":"native-graph-source","project":fixture.project,"run":"b".repeat(32),"profiles":[],"overlay":"inherit","env_metadata":{"metadata_version":1,"overlay":null,"overlay_exists":false,"workloads":{"web":{}},"inactive_scopes":[]}});
        value
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        fs::write(&path, value.to_string()).unwrap();
        Source::read(&path)
    };
    let selected = source(json!({"publish_route":true,"global_domain":"dev.test"}))
        .unwrap()
        .select(&fixture.candidate, fixture.options().deadline)
        .unwrap();
    assert_eq!(selected.review().review_id(), global_review);
    for refused in [
        json!({"global_domain":""}),
        json!({"global_domain":"d".repeat(254)}),
        json!({"global_domain":7}),
    ] {
        assert!(source(refused).is_err());
    }
}

#[test]
fn a_finite_hook_source_selects_and_prepares_the_route_and_a_process_source_refuses_it() {
    // HACK-2947: a version 3 (finite hook) source may carry the route fields,
    // for the preflight and the execution permit alike; version 5 may not.
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let mut project = basic();
    project["host"] = json!({"up":{"before":[{"name":"prepare","command":{"exec":["true"]}}]}});
    project["routes"] = json!({"http":{"web":{"service":"web","port":80,"hostname":"project"}}});
    fixture.write_project(project);
    let root = fixture.project.join(".hack/.internal/native-authored-runs");
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let run = "b".repeat(32);
    let branch: Option<&str> = None;
    let key = format!(
        "{:x}",
        crate::Hex(Sha256::digest(serde_json::to_vec(&branch).unwrap()))
    );
    let private = |path: &Path, value: Value| {
        fs::write(path, value.to_string()).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        let meta = fs::symlink_metadata(path).unwrap();
        json!({"path":path,"dev":meta.dev(),"ino":meta.ino(),"sha256":format!("{:x}",crate::Hex(Sha256::digest(value.to_string().as_bytes())))})
    };
    let owner = private(
        &root.join(format!("{key}.hooks.json")),
        json!({"version":1,"kind":"native-authored-hook-owner","run":run,"project":fixture.project,"branch":branch,"selection":"a".repeat(64),"pid":unsafe{libc::getppid()},"uid":unsafe{libc::getuid()}}),
    );
    let path = root.join(format!("{run}.source.json"));
    let metadata = json!({"metadata_version":1,"overlay":null,"overlay_exists":false,"workloads":{"web":{}},"inactive_scopes":[],"host":{"default":{},"workloads":{}}});
    let request = json!({"request_version":1,"project":fs::read_to_string(fixture.marker()).unwrap(),"global_domain":"dev.test","env_metadata":metadata});
    let hack_config_compiler::environment::PlanResult::Success { semantic_hash, .. } =
        hack_config_compiler::environment::plan(&serde_json::to_vec(&request).unwrap(), &[])
    else {
        panic!("routed hook fixture must compile")
    };
    let permit = |role: &str| {
        private(
            &root.join(format!("{run}.hook-{role}-permit.json")),
            json!({"version":1,"kind":"native-authored-finite-hook-permit","role":role,"run":run,"project":fixture.project,"branch":branch,"semantic_hash":semantic_hash,"owner":owner,"pid":unsafe{libc::getppid()},"uid":unsafe{libc::getuid()}}),
        )
    };
    let write = |wire: &Value| {
        fs::write(&path, wire.to_string()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    };
    let mut wire = json!({"version":3,"kind":"native-graph-source","project":fixture.project,"branch":branch,"run":run,"profiles":[],"overlay":"inherit","env_metadata":metadata});
    wire["hook_permit"] = permit("preflight");
    // The envelope is accepted either way; the review refuses the plan.
    let subset_refused = |execution: bool| {
        let error = Source::read_frontend(&path, execution)
            .unwrap()
            .select(&fixture.candidate, fixture.options().deadline)
            .err()
            .expect("expected a subset refusal");
        assert_eq!(error.code, "native_graph_subset");
    };
    // Without the flag the routed hook project refuses, as before.
    write(&wire);
    subset_refused(false);
    wire["publish_route"] = json!(true);
    wire["global_domain"] = json!("dev.test");
    write(&wire);
    // The ordinary reader still refuses a hook source.
    selection_refused(Source::read(&path));
    let preflight = Source::read_frontend(&path, false)
        .unwrap()
        .select(&fixture.candidate, fixture.options().deadline)
        .unwrap();
    let review = preflight.review().review_id().to_owned();
    wire["hook_permit"] = permit("execution");
    write(&wire);
    let execution = Source::read_frontend(&path, true)
        .unwrap()
        .select(&fixture.candidate, fixture.options().deadline)
        .unwrap();
    // Both permits review the same routed plan.
    assert_eq!(execution.review().review_id(), review);
    let prepared = execution
        .prepare(&fixture.candidate, &native::ManagedValues::new())
        .unwrap();
    let inputs = prepared.input().inputs();
    assert_eq!(
        inputs.route.clone().unwrap().routing.hostnames,
        vec!["fixture.dev.test".to_owned()]
    );
    assert_eq!(inputs.host.as_ref().unwrap().up.before[0].name, "prepare");
    // An execution source without the flag refuses the routed plan.
    wire.as_object_mut().unwrap().remove("publish_route");
    write(&wire);
    subset_refused(true);
    // A host-process source (version 5) refuses both route fields at the read,
    // before its permit is opened.
    for extra in [
        json!({"publish_route":true}),
        json!({"global_domain":"dev.test"}),
    ] {
        let mut persistent = wire.clone();
        persistent["version"] = json!(5);
        persistent
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        write(&persistent);
        selection_refused(Source::read_frontend(&path, true));
        selection_refused(Source::read_frontend(&path, false));
    }
}

#[test]
fn identical_rewrite_of_authored_and_local_files_keeps_the_live_read_pin() {
    let fixture = Fixture::new();
    let local = fixture.project.join(".hack/hack.local.json");
    fs::write(&local, "{\"schema_version\":1}").unwrap();
    let selected = select(&fixture.candidate, fixture.options()).unwrap();
    let pin = selected.read_pin();
    pin.verify(&fixture.candidate).unwrap();
    // An editor's rename-over save of the same bytes: new inode and times.
    for path in [fixture.marker(), local.clone()] {
        let bytes = fs::read(&path).unwrap();
        let staged = path.with_extension("saving");
        fs::write(&staged, &bytes).unwrap();
        fs::rename(&staged, &path).unwrap();
    }
    pin.verify(&fixture.candidate).unwrap();
    // Changed bytes in either file still refuse.
    fs::write(
        &local,
        "{\"schema_version\":1,\"environment\":{\"default_overlay\":null}}",
    )
    .unwrap();
    selection_refused(pin.verify(&fixture.candidate));
    fs::write(&local, "{\"schema_version\":1}").unwrap();
    pin.verify(&fixture.candidate).unwrap();
    let mut value = basic();
    value["services"]["web"]["command"] = json!({"exec":["/bin/false"]});
    fixture.write_project(value);
    selection_refused(pin.verify(&fixture.candidate));
}

/// A version 2 source envelope for the fixture; `pins` is its `image_pins`
/// field, left out when null.
fn pinned_source(fixture: &Fixture, workloads: &Value, pins: Value) -> PathBuf {
    let path = fixture.root.join("source.json");
    let mut source = json!({"version":2,"kind":"native-graph-source","project":fixture.project,"branch":"feature-one","run":"b".repeat(32),"profiles":[],"overlay":"inherit","env_metadata":{"metadata_version":1,"overlay":null,"overlay_exists":false,"workloads":workloads,"inactive_scopes":[]}});
    if !pins.is_null() {
        source["image_pins"] = pins;
    }
    fs::write(&path, source.to_string()).unwrap();
    path
}

#[test]
fn pinned_tag_and_repository_digest_references_run_the_callers_content_ids() {
    let fixture = Fixture::new();
    let digest = format!("docker.io/library/busybox@sha256:{}", "e".repeat(64));
    let authored_id = format!("sha256:{}", "a".repeat(64));
    let tag_id = format!("sha256:{}", "1".repeat(64));
    let digest_id = format!("sha256:{}", "2".repeat(64));
    let mut value = basic();
    value["services"]["web"]["image"] = json!("busybox:1.37.0");
    value["services"]["db"] = json!({"image":digest,"command":{"exec":["/bin/true"]}});
    value["services"]["cache"] = json!({"image":authored_id,"command":{"exec":["/bin/true"]}});
    fixture.write_project(value);
    let workloads = json!({"web":{},"db":{},"cache":{}});
    let deadline = fixture.options().deadline;
    let select_with = |pins: Value| {
        Source::read(&pinned_source(&fixture, &workloads, pins))
            .and_then(|source| source.select(&fixture.candidate, deadline))
    };
    // Without pins the two references refuse as they did before.
    assert_eq!(
        select_with(Value::Null).err().unwrap().code,
        "native_graph_admission"
    );
    // One of two references pinned: the other still refuses.
    assert_eq!(
        select_with(json!({"busybox:1.37.0": tag_id}))
            .err()
            .unwrap()
            .code,
        "native_graph_admission"
    );
    let pins = native::ImagePins::from([
        ("busybox:1.37.0".to_owned(), tag_id.clone()),
        (digest.clone(), digest_id.clone()),
    ]);
    let selected = select_with(serde_json::to_value(&pins).unwrap()).unwrap();
    let compiled = || {
        let mut options = fixture.options();
        options.metadata = metadata(workloads.clone());
        preview(&fixture.candidate, options).unwrap()
    };
    let initial = compiled();
    assert_ne!(initial.authored_review(), selected.review());
    assert_eq!(
        initial.resolve(&fixture.candidate, &pins).unwrap().review(),
        selected.review()
    );
    assert!(
        compiled()
            .resolve(&fixture.candidate, &native::ImagePins::new())
            .is_err()
    );
    let mut wrong = pins.clone();
    wrong.insert("unknown:1".into(), tag_id.clone());
    assert!(compiled().resolve(&fixture.candidate, &wrong).is_err());
    let review = serde_json::to_value(selected.review()).unwrap();
    let review_id = selected.review().review_id().to_owned();
    // The review names the hash of exactly these pins.
    let mut hash = Sha256::new();
    hash.update(b"hack.native-image-pins/v1\0");
    hash.update(serde_json::to_vec(&pins).unwrap());
    assert_eq!(
        review["provenance"]["input"]["image_pins_hash"],
        json!(format!("{:x}", crate::Hex(hash.finalize())))
    );
    // A fixed vector: a frontend that computes the hash from the same pins
    // checks this literal too, so the two cannot drift apart silently.
    assert_eq!(
        review["provenance"]["input"]["image_pins_hash"],
        json!("fcb7fa9ee94d5d534c4d9ddda311b1f693594f0c42197c49a5ffef58196a2c39")
    );
    // The fresh preparation runs the same content IDs under the same review.
    let prepared = selected
        .prepare(&fixture.candidate, &native::ManagedValues::new())
        .unwrap();
    assert_eq!(prepared.input().review().review_id(), review_id);
    let configured = super::super::configuration(prepared.input(), &"c".repeat(32)).unwrap();
    assert_eq!(configured.containers()["web"]["Image"], json!(tag_id));
    assert_eq!(configured.containers()["db"]["Image"], json!(digest_id));
    assert_eq!(
        configured.containers()["cache"]["Image"],
        json!(authored_id)
    );
    // Another content ID for the same reference is another review, so an
    // owner told this review cannot run that image.
    let moved = select_with(json!({
        "busybox:1.37.0": format!("sha256:{}", "3".repeat(64)),
        digest.as_str(): digest_id,
    }))
    .unwrap();
    assert_ne!(moved.review().review_id(), review_id);
    assert!(!fixture.candidate.state_root.exists());
}

#[test]
fn image_pins_are_closed_and_an_empty_map_changes_nothing() {
    let fixture = Fixture::new();
    let workloads = json!({"web":{}});
    let deadline = fixture.options().deadline;
    let id = format!("sha256:{}", "1".repeat(64));
    let select_with = |pins: Value| {
        Source::read(&pinned_source(&fixture, &workloads, pins))
            .and_then(|source| source.select(&fixture.candidate, deadline))
    };
    // No field and an empty map give the review a source had before pins
    // existed, byte for byte.
    let plain = serde_json::to_string(select_with(Value::Null).unwrap().review()).unwrap();
    let empty = serde_json::to_string(select_with(json!({})).unwrap().review()).unwrap();
    let direct = serde_json::to_string(
        select(&fixture.candidate, fixture.options())
            .unwrap()
            .review(),
    )
    .unwrap();
    assert_eq!(plain, empty);
    assert_eq!(plain, direct);
    assert!(!plain.contains("image_pins_hash"));
    // A pin that names the image of no selected workload refuses with its own
    // code and without the reference.
    let error = select_with(json!({"busybox:1.37.0": id})).err().unwrap();
    assert_eq!(error.code, "native_image_pins");
    assert!(!serde_json::to_string(&error).unwrap().contains("busybox"));
    // The shape is closed: a content ID is never pinned again, an ID is
    // exactly `sha256:` and 64 lowercase hex digits, and a reference is
    // bounded plain reference text.
    for pins in [
        json!({format!("sha256:{}", "a".repeat(64)): id}),
        json!({"sha256:short": id}),
        json!({"busybox:1.37.0": "busybox:1.36"}),
        json!({"busybox:1.37.0": format!("sha256:{}", "A".repeat(64))}),
        json!({"busybox:1.37.0": format!("sha256:{}", "1".repeat(63))}),
        json!({"busybox 1.37.0": id}),
        json!({"": id}),
        json!({"b".repeat(513): id}),
        json!({"busybox:1.37.0": 7}),
        json!(["busybox:1.37.0"]),
    ] {
        selection_refused(Source::read(&pinned_source(&fixture, &workloads, pins)));
    }
    assert!(!fixture.candidate.state_root.exists());
}

struct Linked {
    fixture: Fixture,
    primary: PathBuf,
    admin: PathBuf,
}

impl Linked {
    fn new(relative: bool) -> Self {
        let fixture = Fixture::new();
        let primary = fixture.root.join("main repo");
        let admin = primary.join(".git/worktrees/fork");
        fs::create_dir_all(&admin).unwrap();
        fs::create_dir(primary.join(".hack")).unwrap();
        fs::copy(fixture.marker(), primary.join(NATIVE_PROJECT_FILE)).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        let here = fixture.project.join(".git");
        let (to, from) = if relative {
            (
                "../main repo/.git/worktrees/fork".to_owned(),
                "../../../../project/.git".to_owned(),
            )
        } else {
            (admin.display().to_string(), here.display().to_string())
        };
        fs::write(here, format!("gitdir: {to}\n")).unwrap();
        fs::write(admin.join("gitdir"), format!("{from}\n")).unwrap();
        Self {
            fixture,
            primary,
            admin,
        }
    }

    fn direct(&self) -> Result<Preview, CandidateError> {
        preview_direct(
            &self.fixture.candidate,
            self.fixture.options(),
            &DirectLocal::Primary(self.primary.clone()),
        )
    }
}

#[test]
fn direct_inherits_from_the_verified_primary_and_rechecks_primary_inputs() {
    for relative in [false, true] {
        let linked = Linked::new(relative);
        let fixture = &linked.fixture;
        let local = linked.primary.join(".hack/hack.local.json");
        let before = linked.direct().unwrap();
        let isolated = preview_direct(
            &fixture.candidate,
            fixture.options(),
            &DirectLocal::Isolated,
        )
        .unwrap();
        let original = before
            .authored_review()
            .compiler_identity()
            .local_resolution_hash
            .clone();
        fs::write(
            &local,
            r#"{"schema_version":1,"environment":{"default_overlay":null}}"#,
        )
        .unwrap();
        selection_refused(before.assert_fresh(&fixture.candidate));
        isolated.assert_fresh(&fixture.candidate).unwrap();
        let after = linked.direct().unwrap();
        assert_ne!(
            after
                .authored_review()
                .compiler_identity()
                .local_resolution_hash,
            original
        );
        let (selected, _) = after
            .compile_direct(&fixture.candidate, &native::ManagedValues::new(), None)
            .unwrap();
        let pin = selected.read_pin();
        // An editor can replace a config atomically without changing the selection.
        let next = local.with_extension("new");
        fs::copy(&local, &next).unwrap();
        fs::rename(next, &local).unwrap();
        pin.verify(&fixture.candidate).unwrap();
        fs::write(&local, r#"{"schema_version":1}"#).unwrap();
        selection_refused(pin.verify(&fixture.candidate));
        let fresh = linked.direct().unwrap();
        fs::write(linked.primary.join(NATIVE_PROJECT_FILE), "{}").unwrap();
        selection_refused(fresh.assert_fresh(&fixture.candidate));
        assert!(!fixture.candidate.state_root.exists());
    }
}

#[test]
fn direct_rejects_wrong_or_replaced_git_links_and_never_expands_pool_admission() {
    for case in 0..8 {
        let linked = Linked::new(false);
        let fixture = &linked.fixture;
        let direct = linked.direct().unwrap();
        selection_refused(
            linked
                .direct()
                .unwrap()
                .resolve(&fixture.candidate, &native::ImagePins::new()),
        );
        selection_refused(select(&fixture.candidate, fixture.options()));
        let back = linked.admin.join("gitdir");
        let shared = linked.admin.join("commondir");
        let marker = fixture.project.join(".git");
        match case {
            0 => fs::write(back, "/synthetic-private/.git\n").unwrap(),
            1 => fs::write(shared, "../wrong\n").unwrap(),
            2 => fs::write(marker, "gitdir: /synthetic-private\n").unwrap(),
            3 => fs::hard_link(back, fixture.root.join("alias")).unwrap(),
            4 => {
                fs::rename(&back, fixture.root.join("original")).unwrap();
                symlink(fixture.root.join("original"), &back).unwrap();
            }
            5 => fs::write(shared, "../..\n../..\n").unwrap(),
            6 => {
                let real = fixture.root.join("original");
                fs::rename(&linked.admin, &real).unwrap();
                symlink(real, &linked.admin).unwrap();
            }
            _ => symlink(
                fixture.marker(),
                linked.primary.join(".hack/hack.local.json"),
            )
            .unwrap(),
        }
        selection_refused(direct.assert_fresh(&fixture.candidate));
        selection_refused(linked.direct());
        assert!(!fixture.candidate.state_root.exists());
    }
}

#[test]
fn direct_primary_requires_the_project_and_frontend_to_agree_on_inheritance() {
    let linked = Linked::new(false);
    let fixture = &linked.fixture;
    let mut project = basic();
    project["worktree"] = json!({"inherit_local":false});
    fixture.write_project(project);
    selection_refused(linked.direct());
    fs::write(linked.admin.join("gitdir"), "invalid").unwrap();
    let explicit = preview_direct(
        &fixture.candidate,
        fixture.options(),
        &DirectLocal::Unspecified,
    )
    .unwrap();
    explicit.assert_fresh(&fixture.candidate).unwrap();
    fixture.write_project(basic());
    selection_refused(preview_direct(
        &fixture.candidate,
        fixture.options(),
        &DirectLocal::Unspecified,
    ));
    preview_direct(
        &fixture.candidate,
        fixture.options(),
        &DirectLocal::Isolated,
    )
    .unwrap();
    selection_refused(preview_direct(
        &fixture.candidate,
        fixture.options(),
        &DirectLocal::Primary(fixture.root.join("wrong")),
    ));
}
